use std::{ffi::c_void, fs::OpenOptions, path::Path, time::Duration};

use anyhow::{bail, Context, Result};
use rusqlite::{backup::Backup, params_from_iter, types::{Value as SqlValue, ValueRef}, Batch, Connection, OpenFlags};
use serde_json::{json, Value};

use super::{binary, quote, unknown_task, Catalog, DbObject, Grid, Operation, Response, SavedProfile, QUERY_MAX};

extern "C" {
    fn sqlite3_key(db: *mut rusqlite::ffi::sqlite3, key: *const c_void, len: i32) -> i32;
}

fn open_file(path: &Path, flags: OpenFlags, password: &str) -> Result<Connection> {
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    if !password.is_empty() {
        let cipher: String = db.query_row("PRAGMA cipher = 'chacha20'", [], |row| row.get(0))?;
        anyhow::ensure!(cipher.eq_ignore_ascii_case("chacha20"), "无法启用 ChaCha20");
        let len = i32::try_from(password.len())?;
        // The connection is exclusively owned and SQLite copies the key during this call.
        let result = unsafe { sqlite3_key(db.handle(), password.as_ptr().cast(), len) };
        anyhow::ensure!(result == rusqlite::ffi::SQLITE_OK, "无法设置 SQLite 密钥");
    }
    db.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get::<_, i64>(0))
        .context("无法读取 SQLite 文件，请检查文件格式和密码")?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(db)
}

pub(crate) fn read_legacy_profiles(path: &Path, password: &str) -> Result<Vec<SavedProfile>> {
    anyhow::ensure!(!password.is_empty(), "请输入旧版配置库密码");
    let db = open_file(path, OpenFlags::SQLITE_OPEN_READ_ONLY, password)?;
    let json: String =
        db.query_row("SELECT profiles FROM settings WHERE id = 1", [], |row| row.get(0))?;
    Ok(serde_json::from_str(&json)?)
}

pub(super) fn open(path: &str, create: bool, password: &str) -> Result<Connection> {
    if path.trim().is_empty() {
        bail!("请填写 SQLite 文件路径")
    }
    if path == ":memory:" {
        anyhow::ensure!(password.is_empty(), "SQLite 内存演示库无需密码");
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("demo.sql"))?;
        db.pragma_update(None, "foreign_keys", true)?;
        Ok(db)
    } else {
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        open_file(Path::new(path), flags, password)
    }
}

fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => json!(n.to_string()),
        ValueRef::Real(n) => json!(n),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).map_or_else(|_| binary(bytes), |text| json!(text)),
        ValueRef::Blob(bytes) => binary(bytes),
    }
}

fn query(db: &Connection, sql: &str, cap: usize) -> Result<Grid> {
    let mut batch = Batch::new(db, sql);
    let Some(mut statement) = batch.next()? else { bail!("请输入 SQL 语句") };
    if !matches!(batch.next(), Ok(None)) {
        bail!("SQLite 每次执行一条语句，请选中要执行的 SQL");
    }
    let readonly = statement.readonly();
    let mut grid = Grid::columns(&statement.column_names());
    if grid.columns.is_empty() {
        grid.affected = Some(statement.execute([])? as u64);
        return Ok(grid);
    }

    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if grid.rows.len() >= cap {
            grid.truncated = true;
            // RETURNING statements must run to completion so write errors surface.
            if !readonly {
                while rows.next()?.is_some() {}
            }
            break;
        }
        grid.rows.push((0..grid.columns.len()).map(|i| row.get_ref(i).map(cell)).collect::<rusqlite::Result<_>>()?);
    }
    Ok(grid)
}

fn insert_value(value: Value) -> Result<SqlValue> {
    Ok(match value {
        Value::Null => SqlValue::Null,
        Value::Bool(value) => SqlValue::Integer(i64::from(value)),
        Value::String(value) => SqlValue::Text(value),
        Value::Number(value) if value.is_i64() => SqlValue::Integer(value.as_i64().unwrap()),
        Value::Number(value) if value.is_f64() => SqlValue::Real(value.as_f64().unwrap()),
        _ => bail!("字段值必须是字符串、整数、浮点数、布尔值或 null"),
    })
}

fn backup(db: &Connection, path: &Path, password: &str) -> Result<()> {
    OpenOptions::new().write(true).create_new(true).open(path)
        .context("无法创建备份文件。请选择一个尚不存在的路径")?;
    let result = (|| -> Result<()> {
        let mut destination = open_file(path, OpenFlags::SQLITE_OPEN_READ_WRITE, password)?;
        Backup::new(db, &mut destination)?.run_to_completion(128, Duration::from_millis(25), None)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

pub(super) fn run(db: &mut Connection, op: Operation, password: &str) -> Result<Response> {
    let grid = match op {
        Operation::Catalog { .. } => {
            let mut statement = db.prepare(
                "SELECT name,type FROM sqlite_schema WHERE type IN ('table','view') AND name NOT GLOB 'sqlite_*' ORDER BY name"
            )?;
            let objects = statement.query_map([], |row| {
                Ok(DbObject::new("main", row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?.collect::<rusqlite::Result<_>>()?;
            return Ok(Response::Catalog(Catalog::all(objects)));
        }
        Operation::Browse { object, offset, limit } => {
            let table = quote(&object.name, '"', '"');
            let mut metadata = db.prepare("SELECT name FROM pragma_table_xinfo(?1, 'main') WHERE pk > 0 ORDER BY pk")?;
            let primary_key = metadata.query_map([&object.name], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let order = if primary_key.is_empty() { String::new() } else {
                format!(" ORDER BY {}", primary_key.iter().map(|name| quote(name, '"', '"')).collect::<Vec<_>>().join(", "))
            };
            let mut grid = query(db, &format!(r#"SELECT * FROM "main".{table}{order} LIMIT {} OFFSET {offset}"#, limit + 1), limit as usize + 1)?;
            grid.limit(limit as usize);
            grid
        }
        Operation::Structure { object } => {
            let table = quote(&object.name, '\'', '\'');
            query(db, &format!("SELECT name,type,[notnull],dflt_value,pk,hidden FROM pragma_table_xinfo({table}, 'main')"), QUERY_MAX)?
        }
        Operation::Query { text } => query(db, &text, QUERY_MAX)?,
        Operation::Insert { object, values } => {
            let values: std::collections::BTreeMap<String, Value> =
                serde_json::from_str(&values).context("请输入以列名为键的 JSON 对象")?;
            let table = quote(&object.name, '"', '"');
            let target = format!(r#""main".{table}"#);
            let sql = if values.is_empty() {
                format!("INSERT INTO {target} DEFAULT VALUES")
            } else {
                let columns = values.keys().map(|name| quote(name, '"', '"')).collect::<Vec<_>>().join(", ");
                let parameters = vec!["?"; values.len()].join(", ");
                format!("INSERT INTO {target} ({columns}) VALUES ({parameters})")
            };
            let values = values.into_values().map(insert_value).collect::<Result<Vec<_>>>()?;
            Grid { affected: Some(db.execute(&sql, params_from_iter(values))? as u64), ..Grid::default() }
        }
        Operation::Maintain { task, object, argument } => {
            let target = object.map(|obj| format!(r#" "main".{}"#, quote(&obj.name, '"', '"'))).unwrap_or_default();
            match task.as_str() {
                "integrity" => query(db, "PRAGMA main.integrity_check", QUERY_MAX)?,
                "analyze" => query(db, &format!("ANALYZE{target}"), QUERY_MAX)?,
                "vacuum" => query(db, "VACUUM main", QUERY_MAX)?,
                "backup" => {
                    let path = argument.filter(|path| !path.trim().is_empty()).context("请填写备份文件路径")?;
                    backup(db, Path::new(&path), password)?;
                    let mut grid = Grid::columns(&["backup_path"]);
                    grid.rows.push(vec![json!(path)]);
                    grid
                }
                _ => return Err(unknown_task(&task)),
            }
        }
    };
    Ok(Response::Data(grid))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(response: Response) -> Grid {
        match response {
            Response::Data(grid) => grid,
            Response::Catalog(_) => panic!("expected grid"),
        }
    }

    #[test]
    fn browse_uses_primary_key_and_reports_another_page() -> Result<()> {
        let mut db = open(":memory:", false, "")?;
        let object = DbObject::new("main", "orders", "table");
        let Response::Catalog(catalog) = run(&mut db, Operation::Catalog { cursor: None }, "")? else {
            panic!("expected catalog");
        };
        assert_eq!(catalog.objects.len(), 2);
        let first = grid(run(&mut db, Operation::Browse { object: object.clone(), offset: 0, limit: 5 }, "")?);
        let second = grid(run(&mut db, Operation::Browse { object, offset: 5, limit: 5 }, "")?);
        assert_eq!(first.rows[0][0], json!("10477"));
        assert!(first.truncated);
        assert_eq!(second.rows.len(), 1);
        assert!(!second.truncated);
        Ok(())
    }

    #[test]
    fn inserts_literal_values_and_preserves_integer_precision() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, state TEXT DEFAULT 'new')")?;
        let object = DbObject::new("main", "items", "table");
        let values = r#"{"id":9223372036854775807,"name":"O'Reilly"}"#.to_owned();
        let result = grid(run(&mut db, Operation::Insert { object, values }, "")?);
        assert_eq!(result.affected, Some(1));
        let result = query(&db, "SELECT * FROM items; -- comment", 5)?;
        assert_eq!(result.rows, vec![vec![json!("9223372036854775807"), json!("O'Reilly"), json!("new")]]);
        assert!(query(&db, "DELETE FROM items; SELECT 1", 5).is_err());
        assert_eq!(query(&db, "SELECT * FROM items", 5)?.rows.len(), 1);
        Ok(())
    }

    #[test]
    fn backup_writes_a_reopenable_copy_and_rejects_overwrite() -> Result<()> {
        let db = open(":memory:", false, "")?;
        let path = std::env::temp_dir().join(format!("3f-db-client-{}.sqlite", uuid::Uuid::new_v4()));
        backup(&db, &path, "")?;
        let check = (|| -> Result<()> {
            assert!(backup(&db, &path, "").is_err());
            let copy = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            assert_eq!(query(&copy, "SELECT count(*) FROM orders", 5)?.rows, vec![vec![json!("6")]]);
            Ok(())
        })();
        std::fs::remove_file(path)?;
        check
    }

    #[test]
    fn chacha20_file_and_backup_require_the_original_password() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.sqlite");
        let copy = dir.path().join("copy.sqlite");
        let password = "带空格的 ' password";
        let db = open_file(&source, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE, password)?;
        db.execute_batch("CREATE TABLE secret(value); INSERT INTO secret VALUES ('private data')")?;
        backup(&db, &copy, password)?;
        drop(db);

        for path in [&source, &copy] {
            let bytes = std::fs::read(path)?;
            assert!(!bytes.starts_with(b"SQLite format 3"));
            assert!(!bytes.windows(b"private data".len()).any(|window| window == b"private data"));
            let flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
            assert!(open_file(path, flags, "").is_err());
            assert!(open_file(path, flags, "wrong").is_err());
            let reopened = open_file(path, flags, password)?;
            assert_eq!(query(&reopened, "SELECT value FROM secret", 5)?.rows, vec![vec![json!("private data")]]);
        }
        Ok(())
    }

    #[test]
    fn imports_old_profiles_without_a_software_login_or_changes_to_the_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.sqlite");
        let password = "old password";
        let db = open(path.to_str().unwrap(), true, password)?;
        db.execute_batch("CREATE TABLE settings (id INTEGER PRIMARY KEY, profiles TEXT NOT NULL)")?;
        db.execute(
            "INSERT INTO settings VALUES (1, ?1)",
            [r#"[{"id":"test","name":"Local","engine":"sqlite","path":"data.sqlite","encrypted":true,"password":"ignored"}]"#],
        )?;
        drop(db);

        let before = std::fs::read(&path)?;
        assert!(read_legacy_profiles(&path, "wrong").is_err());
        let data = serde_json::to_value(read_legacy_profiles(&path, password)?)?;
        assert_eq!(data, json!([{"id":"test","name":"Local","engine":"sqlite","path":"data.sqlite","encrypted":true}]));
        assert_eq!(std::fs::read(path)?, before);
        Ok(())
    }
}
