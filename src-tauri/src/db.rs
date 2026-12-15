mod document;
mod relational;
pub(crate) mod sqlite;

use std::{collections::HashMap, sync::Arc, time::{Duration, Instant}};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};

const PAGE_MAX: u32 = 200;
const QUERY_MAX: usize = 1_000;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Engine {
    Sqlite,
    Mysql,
    Mariadb,
    Postgres,
    Sqlserver,
    Mongodb,
    Redis,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedProfile {
    id: String,
    name: String,
    engine: Engine,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    create_file: Option<bool>,
    #[serde(default)]
    encrypted: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    engine: Engine,
    #[serde(default)]
    path: String,
    #[serde(default)]
    create_file: bool,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    database: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    uri: String,
    #[serde(default)]
    tls: bool,
}

impl Profile {
    fn port(&self, default: u16) -> u16 {
        if self.port == 0 { default } else { self.port }
    }

    fn redact(&self, message: String) -> String {
        [&self.uri, &self.password].into_iter().filter(|secret| !secret.is_empty())
            .fold(message, |text, secret| text.replace(secret, "[已隐藏]"))
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct DbObject {
    schema: String,
    name: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_token: Option<String>,
}

impl DbObject {
    fn new(schema: impl Into<String>, name: impl Into<String>, kind: impl Into<String>) -> Self {
        Self { schema: schema.into(), name: name.into(), kind: kind.into(), key_token: None }
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Grid {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    affected: Option<u64>,
    truncated: bool,
    elapsed_ms: u64,
}

impl Grid {
    fn columns(names: &[&str]) -> Self {
        Self { columns: names.iter().map(ToString::to_string).collect(), ..Self::default() }
    }

    fn limit(&mut self, cap: usize) {
        self.truncated = self.rows.len() > cap;
        self.rows.truncate(cap);
    }
}

#[derive(Serialize)]
pub(crate) struct Catalog {
    objects: Vec<DbObject>,
    next_cursor: Option<String>,
}

impl Catalog {
    fn all(objects: Vec<DbObject>) -> Self {
        Self { objects, next_cursor: None }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Operation {
    Catalog { cursor: Option<String> },
    Browse { object: DbObject, offset: u32, limit: u32 },
    Structure { object: DbObject },
    Query { text: String },
    Insert { object: DbObject, values: String },
    Maintain { task: String, object: Option<DbObject>, argument: Option<String> },
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Response {
    Catalog(Catalog),
    Data(Grid),
}

enum Connection {
    Sqlite(Mutex<rusqlite::Connection>, String),
    Mysql(sqlx::MySqlPool),
    Postgres(sqlx::PgPool),
    Sqlserver(Mutex<relational::SqlServer>),
    Mongodb(mongodb::Database),
    Redis(redis::aio::MultiplexedConnection),
}

struct Session {
    connection: Arc<Connection>,
    profile: Profile,
    database: Option<String>,
    revision: uuid::Uuid,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Target {
    pub id: String,
    pub engine: Engine,
    pub database: Option<String>,
    pub revision: uuid::Uuid,
}

#[derive(Default)]
pub(crate) struct Sessions(RwLock<HashMap<String, Session>>);

impl Sessions {
    pub(crate) async fn targets(&self) -> Vec<Target> {
        let sessions = self.0.read().await;
        let mut targets: Vec<_> = sessions.iter().map(|(id, session)| Target {
            id: id.clone(),
            engine: session.profile.engine,
            database: session.database.clone(),
            revision: session.revision,
        }).collect();
        targets.sort_by(|a, b| a.id.cmp(&b.id));
        targets
    }

    pub(crate) async fn agent_operation(
        &self, id: &str, revision: uuid::Uuid, operation: Operation,
    ) -> Result<Response, String> {
        let (connection, isolated) = {
            let sessions = self.0.read().await;
            let session = sessions.get(id).filter(|session| session.revision == revision)
                .ok_or("连接或数据库已切换，请重新授权")?;
            let memory = matches!(session.profile.engine, Engine::Sqlite) && session.profile.path == ":memory:";
            if memory && matches!(operation, Operation::Query { .. }) {
                return Err("内存 SQLite 仅支持结构化 MCP 操作".into());
            }
            let isolated = (!memory).then(|| {
                let mut profile = session.profile.clone();
                profile.create_file = false;
                (profile, session.database.clone())
            });
            if matches!(session.profile.engine, Engine::Mysql | Engine::Mariadb) {
                let object = match &operation {
                    Operation::Browse { object, .. } | Operation::Structure { object } => Some(object),
                    Operation::Maintain { object, .. } => object.as_ref(),
                    _ => None,
                };
                if object.is_some_and(|object| session.database.as_deref() != Some(&object.schema)) {
                    return Err("对象不属于已授权数据库".into());
                }
            }
            (session.connection.clone(), isolated)
        };
        let connection = if let Some((profile, database)) = isolated {
            let (conn, _) = connect_profile(&profile, database.as_deref()).await?;
            if !self.0.read().await.get(id).is_some_and(|session| session.revision == revision) {
                return Err("连接或数据库已切换，请重新授权".into());
            }
            Arc::new(conn)
        } else {
            connection
        };
        execute(connection, operation).await
    }

    pub(crate) async fn agent_databases(&self, id: &str, revision: uuid::Uuid) -> Result<Vec<String>, String> {
        let conn = self.0.read().await.get(id).filter(|session| session.revision == revision)
            .map(|session| session.connection.clone()).ok_or("连接或数据库已切换，请重新授权")?;
        databases(&conn).await
    }
}

async fn open(profile: &Profile, database: Option<&str>) -> Result<(Connection, Option<String>)> {
    let mut selected = profile.clone();
    if let Some(database) = database {
        selected.database = database.to_owned();
    }
    match profile.engine {
        Engine::Sqlite => {
            if profile.encrypted && profile.password.is_empty() {
                bail!("请输入 SQLite 文件密码");
            }
            let path = profile.path.clone();
            let create = profile.create_file;
            let password = profile.password.clone();
            let (db, password) = tauri::async_runtime::spawn_blocking(move || {
                Ok::<_, anyhow::Error>((sqlite::open(&path, create, &password)?, password))
            }).await??;
            Ok((Connection::Sqlite(Mutex::new(db), password), Some("main".into())))
        }
        Engine::Mysql | Engine::Mariadb => {
            let pool = relational::open_mysql(&selected).await?;
            let current = (!selected.database.is_empty()).then_some(selected.database);
            Ok((Connection::Mysql(pool), current))
        }
        Engine::Postgres => {
            let pool = relational::open_postgres(&selected).await?;
            let current = sqlx::query_scalar("SELECT current_database()::text").fetch_one(&pool).await?;
            Ok((Connection::Postgres(pool), Some(current)))
        }
        Engine::Sqlserver => {
            let mut client = relational::open_sqlserver(&selected).await?;
            let current = relational::sqlserver_database(&mut client).await?;
            Ok((Connection::Sqlserver(Mutex::new(client)), Some(current)))
        }
        Engine::Mongodb => {
            let (db, current) = document::open_mongo(profile, database).await?;
            Ok((Connection::Mongodb(db), current))
        }
        Engine::Redis => {
            let (conn, current) = document::open_redis(&selected).await?;
            Ok((Connection::Redis(conn), Some(current)))
        }
    }
}

#[tauri::command]
pub(crate) async fn db_connect(
    sessions: tauri::State<'_, Sessions>,
    id: String,
    profile: Profile,
    database: Option<String>,
) -> Result<Option<String>, String> {
    let (connection, database) = connect_profile(&profile, database.as_deref()).await?;
    sessions.0.write().await.insert(id, Session {
        connection: Arc::new(connection), profile, database: database.clone(), revision: uuid::Uuid::new_v4(),
    });
    Ok(database)
}

async fn connect_profile(profile: &Profile, database: Option<&str>) -> Result<(Connection, Option<String>), String> {
    tokio::time::timeout(Duration::from_secs(15), open(profile, database)).await
        .map_err(|_| "连接超时".to_owned())?
        .map_err(|error| profile.redact(format!("{error:#}")))
}

#[tauri::command]
pub(crate) async fn db_disconnect(sessions: tauri::State<'_, Sessions>, id: String) -> Result<(), String> {
    sessions.0.write().await.remove(&id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn db_databases(
    sessions: tauri::State<'_, Sessions>,
    id: String,
) -> Result<Vec<String>, String> {
    let connection = sessions.0.read().await.get(&id).map(|session| session.connection.clone())
        .ok_or_else(|| "请先连接数据库".to_owned())?;
    databases(&connection).await
}

async fn databases(connection: &Connection) -> Result<Vec<String>, String> {
    tokio::time::timeout(Duration::from_secs(8), list_databases(connection)).await
        .map_err(|_| "读取数据库列表超时".to_owned())?
        .map_err(|error| format!("{error:#}"))
}

async fn list_databases(connection: &Connection) -> Result<Vec<String>> {
    Ok(match connection {
        Connection::Sqlite(..) => vec!["main".into()],
        Connection::Mysql(pool) => sqlx::query_scalar("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME")
            .fetch_all(pool).await?,
        Connection::Postgres(pool) => sqlx::query_scalar(
            "SELECT datname::text FROM pg_database WHERE datallowconn AND NOT datistemplate AND has_database_privilege(oid, 'CONNECT') ORDER BY datname"
        ).fetch_all(pool).await?,
        Connection::Sqlserver(client) => relational::sqlserver_databases(&mut *client.lock().await).await?,
        Connection::Mongodb(database) => database.client().list_database_names().authorized_databases(true).await?,
        Connection::Redis(conn) => document::redis_databases(conn).await?,
    })
}

#[tauri::command]
pub(crate) async fn db_operation(
    sessions: tauri::State<'_, Sessions>,
    id: String,
    operation: Operation,
) -> Result<Response, String> {
    let conn = sessions.0.read().await.get(&id).map(|session| session.connection.clone())
        .ok_or_else(|| "请先连接数据库".to_owned())?;
    execute(conn, operation).await
}

async fn execute(conn: Arc<Connection>, mut operation: Operation) -> Result<Response, String> {
    match &mut operation {
        Operation::Browse { limit, .. } => *limit = (*limit).clamp(1, PAGE_MAX),
        Operation::Query { text } if text.trim().is_empty() => return Err("请填写查询命令".into()),
        _ => {}
    }

    let start = Instant::now();
    let mut response = match conn.as_ref() {
        Connection::Sqlite(..) => tauri::async_runtime::spawn_blocking(move || {
            let Connection::Sqlite(db, password) = conn.as_ref() else { bail!("连接类型错误") };
            sqlite::run(&mut db.blocking_lock(), operation, password)
        }).await.map_err(|error| error.to_string())?,
        Connection::Mysql(pool) => relational::mysql(pool, operation).await,
        Connection::Postgres(pool) => relational::postgres(pool, operation).await,
        Connection::Sqlserver(client) => relational::sqlserver(&mut *client.lock().await, operation).await,
        Connection::Mongodb(db) => document::mongo(db, operation).await,
        Connection::Redis(conn) => document::redis(conn.clone(), operation).await,
    }.map_err(|error| format!("{error:#}"))?;

    if let Response::Data(grid) = &mut response {
        grid.elapsed_ms = start.elapsed().as_millis() as u64;
    }
    Ok(response)
}

fn quote(name: &str, left: char, right: char) -> String {
    format!("{left}{}{right}", name.replace(right, &right.to_string().repeat(2)))
}

fn required_object(object: Option<DbObject>) -> Result<DbObject> {
    object.ok_or_else(|| anyhow!("请先选择数据库对象"))
}

fn unknown_task(task: &str) -> anyhow::Error {
    anyhow!("当前连接不支持维护操作 {task}")
}

fn binary(bytes: &[u8]) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    serde_json::json!({ "$binary": STANDARD.encode(bytes) })
}
