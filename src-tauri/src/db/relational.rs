use anyhow::{bail, Context, Result};
use futures_util::TryStreamExt;
use serde_json::{json, Value};
use sqlx::{
    mysql::{MySqlConnectOptions, MySqlPoolOptions, MySqlRow, MySqlSslMode},
    postgres::{PgConnectOptions, PgPoolOptions, PgRow, PgSslMode},
    Column, Executor, Row, TypeInfo, ValueRef,
};
use tiberius::{Client, ColumnData, Config, EncryptionLevel, QueryItem};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::{binary, quote, required_object, unknown_task, Catalog, DbObject, Grid, Operation, Profile, Response, QUERY_MAX};

pub(super) type SqlServer = Client<Compat<TcpStream>>;

pub(super) async fn open_mysql(profile: &Profile) -> Result<sqlx::MySqlPool> {
    let mut options = MySqlConnectOptions::new()
        .host(&profile.host).port(profile.port(3306))
        .username(&profile.username).password(&profile.password)
        .ssl_mode(if profile.tls { MySqlSslMode::VerifyIdentity } else { MySqlSslMode::Disabled });
    if !profile.database.is_empty() {
        options = options.database(&profile.database);
    }
    let pool = MySqlPoolOptions::new().max_connections(1).idle_timeout(None).max_lifetime(None).connect_with(options).await?;
    Ok(pool)
}

pub(super) async fn open_postgres(profile: &Profile) -> Result<sqlx::PgPool> {
    let options = PgConnectOptions::new()
        .host(&profile.host).port(profile.port(5432))
        .username(&profile.username).password(&profile.password)
        .ssl_mode(if profile.tls { PgSslMode::VerifyFull } else { PgSslMode::Disable });
    let connect = |database: &str| {
        PgPoolOptions::new()
            .max_connections(1).idle_timeout(None).max_lifetime(None)
            .connect_with(options.clone().database(database))
    };
    if !profile.database.is_empty() {
        return Ok(connect(&profile.database).await?);
    }
    let mut last_error = None;
    for database in ["postgres", profile.username.as_str(), "template1"] {
        if database.is_empty() { continue; }
        match connect(database).await {
            Ok(pool) => return Ok(pool),
            Err(error) if error.as_database_error().and_then(|cause| cause.code())
                .is_some_and(|code| matches!(code.as_ref(), "3D000" | "42501")) =>
            {
                last_error = Some(error);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(last_error.context("无法连接到 PostgreSQL 默认数据库")?.into())
}

pub(super) async fn open_sqlserver(profile: &Profile) -> Result<SqlServer> {
    let mut config = Config::new();
    config.host(&profile.host);
    config.port(profile.port(1433));
    if !profile.database.is_empty() {
        config.database(&profile.database);
    }
    config.authentication(tiberius::AuthMethod::sql_server(&profile.username, &profile.password));
    config.encryption(if profile.tls { EncryptionLevel::Required } else { EncryptionLevel::Off });
    let tcp = TcpStream::connect(config.get_addr()).await?;
    tcp.set_nodelay(true)?;
    Ok(Client::connect(config, tcp.compat_write()).await?)
}

pub(super) async fn sqlserver_database(client: &mut SqlServer) -> Result<String> {
    let row = client.simple_query("SELECT DB_NAME()").await?.into_row().await?
        .context("无法确定 SQL Server 当前数据库")?;
    Ok(row.try_get::<&str, _>(0)?.context("无法确定 SQL Server 当前数据库")?.into())
}

pub(super) async fn sqlserver_databases(client: &mut SqlServer) -> Result<Vec<String>> {
    let rows = client.simple_query("SELECT name FROM sys.databases WHERE state = 0 AND HAS_DBACCESS(name) = 1")
        .await?.into_first_result().await?;
    rows.into_iter().map(|row| Ok(row.try_get::<&str, _>(0)?.context("缺少数据库名")?.into())).collect()
}

fn mysql_value(row: &MySqlRow, index: usize) -> Value {
    let Ok(raw) = row.try_get_raw(index) else { return Value::Null };
    if raw.is_null() { return Value::Null; }
    macro_rules! get {
        ($ty:ty) => { row.try_get_unchecked::<$ty, _>(index).ok().map(|value| json!(value)) };
    }
    macro_rules! text {
        ($ty:ty) => { row.try_get_unchecked::<$ty, _>(index).ok().map(|value| json!(value.to_string())) };
    }
    let info = raw.type_info();
    let name = info.name();
    let value = if name.ends_with(" UNSIGNED") || name == "BIT" {
        text!(u64)
    } else {
        match name {
            "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "BIGINT" | "YEAR" | "BOOLEAN" => text!(i64),
            "FLOAT" => get!(f32),
            "DOUBLE" => get!(f64),
            "DECIMAL" => text!(sqlx::types::BigDecimal),
            "DATE" => text!(chrono::NaiveDate),
            "DATETIME" | "TIMESTAMP" => text!(chrono::NaiveDateTime),
            "TIME" => text!(sqlx::mysql::types::MySqlTime),
            "JSON" => row.try_get_unchecked(index).ok(),
            "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB" | "GEOMETRY" => {
                row.try_get_unchecked::<Vec<u8>, _>(index).ok().map(|bytes| binary(&bytes))
            }
            _ => get!(String),
        }
    };
    value.or_else(|| get!(String)).unwrap_or_else(|| json!(format!("[{name}]")))
}

fn pg_value(row: &PgRow, index: usize) -> Value {
    let Ok(raw) = row.try_get_raw(index) else { return Value::Null };
    if raw.is_null() { return Value::Null; }
    macro_rules! get {
        ($ty:ty) => { row.try_get_unchecked::<$ty, _>(index).ok().map(|value| json!(value)) };
    }
    macro_rules! text {
        ($ty:ty) => { row.try_get_unchecked::<$ty, _>(index).ok().map(|value| json!(value.to_string())) };
    }
    let info = raw.type_info();
    let name = info.name();
    let value = match name {
        "BOOL" => get!(bool),
        "INT2" => get!(i16),
        "INT4" => get!(i32),
        "INT8" => text!(i64),
        "OID" => row.try_get_unchecked::<sqlx::postgres::types::Oid, _>(index).ok().map(|oid| json!(oid.0)),
        "FLOAT4" => get!(f32),
        "FLOAT8" => get!(f64),
        "NUMERIC" => text!(sqlx::types::BigDecimal),
        "DATE" => text!(chrono::NaiveDate),
        "TIME" => text!(chrono::NaiveTime),
        "TIMESTAMP" => text!(chrono::NaiveDateTime),
        "TIMESTAMPTZ" => text!(chrono::DateTime<chrono::Utc>),
        "UUID" => text!(uuid::Uuid),
        "INET" | "CIDR" => text!(sqlx::types::ipnetwork::IpNetwork),
        "JSON" | "JSONB" => row.try_get_unchecked(index).ok(),
        "BYTEA" => row.try_get_unchecked::<Vec<u8>, _>(index).ok().map(|bytes| binary(&bytes)),
        "BOOL[]" => get!(Vec<Option<bool>>),
        "INT2[]" => get!(Vec<Option<i16>>),
        "INT4[]" => get!(Vec<Option<i32>>),
        "FLOAT4[]" => get!(Vec<Option<f32>>),
        "FLOAT8[]" => get!(Vec<Option<f64>>),
        "TEXT[]" | "VARCHAR[]" | "NAME[]" => get!(Vec<Option<String>>),
        _ => get!(String),
    };
    value.unwrap_or_else(|| json!(format!("[{name}]")))
}

async fn mysql_query(pool: &sqlx::MySqlPool, sql: &str, cap: usize) -> Result<Grid> {
    let mut rows = pool.fetch_many(sqlx::raw_sql(sql));
    let mut grid = Grid::default();
    let mut affected = 0u64;
    while let Some(item) = rows.try_next().await? {
        match item {
            sqlx::Either::Left(result) => affected = affected.saturating_add(result.rows_affected()),
            sqlx::Either::Right(row) => {
                let columns: Vec<_> = row.columns().iter().map(|col| col.name().to_owned()).collect();
                if grid.columns.is_empty() { grid.columns = columns.clone(); }
                if grid.rows.len() == cap || grid.columns != columns {
                    grid.truncated = true;
                } else {
                    grid.rows.push((0..columns.len()).map(|index| mysql_value(&row, index)).collect());
                }
            }
        }
    }
    if grid.columns.is_empty() { grid.affected = Some(affected); }
    Ok(grid)
}

async fn pg_query(pool: &sqlx::PgPool, sql: &str, cap: usize) -> Result<Grid> {
    let mut rows = pool.fetch_many(sqlx::raw_sql(sql));
    let mut grid = Grid::default();
    let mut affected = 0u64;
    while let Some(item) = rows.try_next().await? {
        match item {
            sqlx::Either::Left(result) => affected = affected.saturating_add(result.rows_affected()),
            sqlx::Either::Right(row) => {
                let columns: Vec<_> = row.columns().iter().map(|col| col.name().to_owned()).collect();
                if grid.columns.is_empty() { grid.columns = columns.clone(); }
                if grid.rows.len() == cap || grid.columns != columns {
                    grid.truncated = true;
                } else {
                    grid.rows.push((0..columns.len()).map(|index| pg_value(&row, index)).collect());
                }
            }
        }
    }
    if grid.columns.is_empty() { grid.affected = Some(affected); }
    Ok(grid)
}

fn objects(rows: Vec<(String, String, String)>) -> Response {
    Response::Catalog(Catalog::all(rows.into_iter().map(|(schema, name, kind)| DbObject::new(schema, name, kind)).collect()))
}

fn mysql_target(object: &DbObject) -> String {
    let tick = char::from(96);
    format!("{}.{}", quote(&object.schema, tick, tick), quote(&object.name, tick, tick))
}

pub(super) async fn mysql(pool: &sqlx::MySqlPool, op: Operation) -> Result<Response> {
    let grid = match op {
        Operation::Insert { .. } => bail!("请使用查询编辑器写入 MySQL"),
        Operation::Catalog { .. } => {
            return Ok(objects(sqlx::query_as(
                "SELECT TABLE_SCHEMA,TABLE_NAME,IF(TABLE_TYPE='VIEW','view','table') FROM information_schema.TABLES WHERE TABLE_SCHEMA=DATABASE() ORDER BY TABLE_NAME"
            ).fetch_all(pool).await?));
        }
        Operation::Browse { object, offset, limit } => {
            let target = mysql_target(&object);
            let sql = format!("SELECT * FROM {target} LIMIT {} OFFSET {offset}", limit + 1);
            let mut grid = mysql_query(pool, &sql, limit as usize + 1).await?;
            if grid.columns.is_empty() {
                grid.columns = pool.describe(&sql).await?.columns().iter().map(|col| col.name().to_owned()).collect();
                grid.affected = None;
            }
            grid.limit(limit as usize);
            grid
        }
        Operation::Structure { object } => {
            mysql_query(pool, &format!("SHOW FULL COLUMNS FROM {}", mysql_target(&object)), QUERY_MAX).await?
        }
        Operation::Query { text } => mysql_query(pool, &text, QUERY_MAX).await?,
        Operation::Maintain { task, object, .. } => {
            let keyword = match task.as_str() {
                "check" => "CHECK",
                "analyze" => "ANALYZE",
                "optimize" => "OPTIMIZE",
                _ => return Err(unknown_task(&task)),
            };
            let target = mysql_target(&required_object(object)?);
            mysql_query(pool, &format!("{keyword} TABLE {target}"), QUERY_MAX).await?
        }
    };
    Ok(Response::Data(grid))
}

fn pg_target(object: &DbObject) -> String {
    format!("{}.{}", quote(&object.schema, '"', '"'), quote(&object.name, '"', '"'))
}

pub(super) async fn postgres(pool: &sqlx::PgPool, op: Operation) -> Result<Response> {
    let grid = match op {
        Operation::Insert { .. } => bail!("请使用查询编辑器写入 PostgreSQL"),
        Operation::Catalog { .. } => {
            return Ok(objects(sqlx::query_as(
                "SELECT n.nspname::text,c.relname::text,CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' ELSE 'table' END
                 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
                 WHERE c.relkind IN ('r','p','v','m','f') AND n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg_%'
                 AND has_schema_privilege(n.oid,'USAGE') AND has_table_privilege(c.oid,'SELECT') ORDER BY 1,2"
            ).fetch_all(pool).await?));
        }
        Operation::Browse { object, offset, limit } => {
            let sql = format!("SELECT * FROM {} LIMIT {} OFFSET {offset}", pg_target(&object), limit + 1);
            let mut grid = pg_query(pool, &sql, limit as usize + 1).await?;
            if grid.columns.is_empty() {
                grid.columns = pool.describe(&sql).await?.columns().iter().map(|col| col.name().to_owned()).collect();
                grid.affected = None;
            }
            grid.limit(limit as usize);
            grid
        }
        Operation::Structure { object } => {
            let rows: Vec<(String, String, bool, Option<String>)> = sqlx::query_as(
                "SELECT a.attname::text,format_type(a.atttypid,a.atttypmod),a.attnotnull,pg_get_expr(d.adbin,d.adrelid)
                 FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace
                 LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum
                 WHERE n.nspname=$1 AND c.relname=$2 AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum"
            ).bind(&object.schema).bind(&object.name).fetch_all(pool).await?;
            let mut grid = Grid::columns(&["column_name", "data_type", "not_null", "default"]);
            grid.rows = rows.into_iter().map(|(name, kind, required, default)| vec![json!(name), json!(kind), json!(required), json!(default)]).collect();
            grid
        }
        Operation::Query { text } => pg_query(pool, &text, QUERY_MAX).await?,
        Operation::Maintain { task, object, .. } => {
            let keyword = match task.as_str() {
                "analyze" => "ANALYZE",
                "vacuum" => "VACUUM (ANALYZE)",
                "reindex" => "REINDEX TABLE",
                _ => return Err(unknown_task(&task)),
            };
            pg_query(pool, &format!("{keyword} {}", pg_target(&required_object(object)?)), QUERY_MAX).await?
        }
    };
    Ok(Response::Data(grid))
}

fn server_target(object: &DbObject) -> String {
    format!("{}.{}", quote(&object.schema, '[', ']'), quote(&object.name, '[', ']'))
}

fn server_cell(value: ColumnData<'_>) -> Value {
    macro_rules! number { ($val:expr) => { $val.map_or(Value::Null, |n| json!(n)) }; }
    macro_rules! text { ($val:expr) => { $val.map_or(Value::Null, |n| json!(n.to_string())) }; }
    match value {
        ColumnData::U8(v) => number!(v),
        ColumnData::I16(v) => number!(v),
        ColumnData::I32(v) => number!(v),
        ColumnData::I64(v) => text!(v),
        ColumnData::F32(v) => number!(v),
        ColumnData::F64(v) => number!(v),
        ColumnData::Bit(v) => number!(v),
        ColumnData::String(v) => number!(v),
        ColumnData::Guid(v) => text!(v),
        ColumnData::Binary(v) => v.map_or(Value::Null, |bytes| binary(&bytes)),
        ColumnData::Numeric(v) => text!(v),
        ColumnData::Xml(v) => v.map_or(Value::Null, |xml| json!(xml.to_string())),
        ColumnData::DateTime(v) => v.map_or(Value::Null, |x| json!(format!("{x:?}"))),
        ColumnData::SmallDateTime(v) => v.map_or(Value::Null, |x| json!(format!("{x:?}"))),
        ColumnData::Time(v) => v.map_or(Value::Null, |x| json!(format!("{x:?}"))),
        ColumnData::Date(v) => v.map_or(Value::Null, |x| json!(format!("{x:?}"))),
        ColumnData::DateTime2(v) => v.map_or(Value::Null, |x| json!(format!("{x:?}"))),
        ColumnData::DateTimeOffset(v) => v.map_or(Value::Null, |x| json!(format!("{x:?}"))),
    }
}

async fn server_query(client: &mut SqlServer, sql: &str, cap: usize) -> Result<Grid> {
    let mut stream = client.simple_query(sql).await?;
    let mut grid = Grid::default();
    let mut first = true;
    while let Some(item) = stream.try_next().await? {
        match item {
            QueryItem::Metadata(meta) if grid.columns.is_empty() => {
                grid.columns = meta.columns().iter().map(|column| column.name().to_owned()).collect();
            }
            QueryItem::Metadata(_) => { first = false; grid.truncated = true; }
            QueryItem::Row(row) if first && grid.rows.len() < cap => {
                let values = row.columns().iter().enumerate().map(|(i, _)| {
                    if let Ok(Some(date)) = row.try_get::<chrono::NaiveDateTime, _>(i) { return Some(json!(date.to_string())); }
                    if let Ok(Some(date)) = row.try_get::<chrono::DateTime<chrono::FixedOffset>, _>(i) { return Some(json!(date.to_rfc3339())); }
                    if let Ok(Some(date)) = row.try_get::<chrono::NaiveDate, _>(i) { return Some(json!(date.to_string())); }
                    if let Ok(Some(time)) = row.try_get::<chrono::NaiveTime, _>(i) { return Some(json!(time.to_string())); }
                    None
                }).collect::<Vec<_>>();
                grid.rows.push(row.into_iter().zip(values).map(|(cell, decoded)| decoded.unwrap_or_else(|| server_cell(cell))).collect());
            }
            QueryItem::Row(_) => grid.truncated = true,
        }
    }
    Ok(grid)
}

pub(super) async fn sqlserver(client: &mut SqlServer, op: Operation) -> Result<Response> {
    let grid = match op {
        Operation::Insert { .. } => bail!("请使用查询编辑器写入 SQL Server"),
        Operation::Catalog { .. } => {
            let rows = client.simple_query(
                "SELECT TABLE_SCHEMA,TABLE_NAME,CASE WHEN TABLE_TYPE='VIEW' THEN 'view' ELSE 'table' END FROM INFORMATION_SCHEMA.TABLES ORDER BY TABLE_SCHEMA,TABLE_NAME"
            ).await?.into_first_result().await?;
            let objects = rows.into_iter().map(|row| -> Result<_> {
                Ok(DbObject::new(
                    row.try_get::<&str, _>(0)?.context("缺少架构名称")?,
                    row.try_get::<&str, _>(1)?.context("缺少对象名称")?,
                    row.try_get::<&str, _>(2)?.context("缺少对象类型")?,
                ))
            }).collect::<Result<_>>()?;
            return Ok(Response::Catalog(Catalog::all(objects)));
        }
        Operation::Browse { object, offset, limit } => {
            let target = server_target(&object);
            let mut grid = server_query(client, &format!("SELECT * FROM {target} ORDER BY (SELECT NULL) OFFSET {offset} ROWS FETCH NEXT {} ROWS ONLY", limit + 1), limit as usize + 1).await?;
            grid.limit(limit as usize);
            grid
        }
        Operation::Structure { object } => {
            let rows = client.query(
                "SELECT COLUMN_NAME,DATA_TYPE,IS_NULLABLE,COLUMN_DEFAULT,CHARACTER_MAXIMUM_LENGTH FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA=@P1 AND TABLE_NAME=@P2 ORDER BY ORDINAL_POSITION",
                &[&object.schema, &object.name],
            ).await?.into_first_result().await?;
            let mut grid = Grid::columns(&["column_name", "data_type", "nullable", "default", "max_length"]);
            grid.rows = rows.into_iter().map(|row| row.into_iter().map(server_cell).collect()).collect();
            grid
        }
        Operation::Query { text } => server_query(client, &text, QUERY_MAX).await?,
        Operation::Maintain { task, object, .. } => {
            let sql = match task.as_str() {
                "check" => "DBCC CHECKDB WITH NO_INFOMSGS".to_owned(),
                "analyze" => format!("UPDATE STATISTICS {}", server_target(&required_object(object)?)),
                "reorganize" => format!("ALTER INDEX ALL ON {} REORGANIZE", server_target(&required_object(object)?)),
                _ => return Err(unknown_task(&task)),
            };
            server_query(client, &sql, QUERY_MAX).await?
        }
    };
    Ok(Response::Data(grid))
}
