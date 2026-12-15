use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    sync::Mutex,
    time::Instant,
};

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{Operation, Sessions, Target};

const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const CONNECTION: &str = "connection_id";
const OBJECT: &str = "object";

#[derive(Serialize)]
struct Tool {
    name: &'static str,
    description: &'static str,
    engines: &'static [&'static str],
    required: &'static [&'static str],
    task: Option<&'static str>,
}

const SQL: &[&str] = &["sqlite", "mysql", "mariadb", "postgres", "sqlserver"];
const TABLE_DB: &[&str] = &["mysql", "mariadb"];
const SQLITE: &[&str] = &["sqlite"];
const POSTGRES: &[&str] = &["postgres"];
const SERVER: &[&str] = &["sqlserver"];
const MONGO: &[&str] = &["mongodb"];
const REDIS: &[&str] = &["redis"];

const TOOLS: &[Tool] = &[
    Tool { name: "db_list_databases", description: "列出账号可见的数据库", engines: &[], required: &[CONNECTION], task: None },
    Tool { name: "db_catalog", description: "列出表、视图、集合或 Redis 键", engines: &[], required: &[CONNECTION], task: None },
    Tool { name: "db_browse", description: "分页读取数据或预览 Redis 键", engines: &[], required: &[CONNECTION, OBJECT], task: None },
    Tool { name: "db_export_csv", description: "以 CSV 返回一页对象数据", engines: &[], required: &[CONNECTION, OBJECT], task: None },
    Tool { name: "db_structure", description: "读取列定义或集合索引", engines: &["sqlite", "mysql", "mariadb", "postgres", "sqlserver", "mongodb"], required: &[CONNECTION, OBJECT], task: None },
    Tool { name: "db_insert", description: "插入 SQLite 数据行", engines: SQLITE, required: &[CONNECTION, OBJECT, "values"], task: None },
    Tool { name: "db_sql", description: "执行原始 SQL。可读写、修改结构，并可访问数据库账号有权访问的其他资源", engines: SQL, required: &[CONNECTION, "text"], task: None },
    Tool { name: "db_mongodb_command", description: "执行原始 MongoDB 命令。权限范围由数据库账号决定", engines: MONGO, required: &[CONNECTION, "text"], task: None },
    Tool { name: "db_redis_command", description: "执行原始 Redis 命令。权限范围由 Redis ACL 决定", engines: REDIS, required: &[CONNECTION, "text"], task: None },
    Tool { name: "db_sqlite_integrity", description: "检查 SQLite 完整性", engines: SQLITE, required: &[CONNECTION], task: Some("integrity") },
    Tool { name: "db_sqlite_analyze", description: "更新 SQLite 统计信息", engines: SQLITE, required: &[CONNECTION], task: Some("analyze") },
    Tool { name: "db_sqlite_vacuum", description: "回收 SQLite 空间", engines: SQLITE, required: &[CONNECTION], task: Some("vacuum") },
    Tool { name: "db_sqlite_backup", description: "备份 SQLite 到客户端的备份目录", engines: SQLITE, required: &[CONNECTION], task: Some("backup") },
    Tool { name: "db_mysql_check", description: "检查 MySQL 或 MariaDB 表", engines: TABLE_DB, required: &[CONNECTION, OBJECT], task: Some("check") },
    Tool { name: "db_mysql_analyze", description: "更新 MySQL 或 MariaDB 表统计信息", engines: TABLE_DB, required: &[CONNECTION, OBJECT], task: Some("analyze") },
    Tool { name: "db_mysql_optimize", description: "优化 MySQL 或 MariaDB 表", engines: TABLE_DB, required: &[CONNECTION, OBJECT], task: Some("optimize") },
    Tool { name: "db_postgres_analyze", description: "更新 PostgreSQL 表统计信息", engines: POSTGRES, required: &[CONNECTION, OBJECT], task: Some("analyze") },
    Tool { name: "db_postgres_vacuum", description: "清理 PostgreSQL 表", engines: POSTGRES, required: &[CONNECTION, OBJECT], task: Some("vacuum") },
    Tool { name: "db_postgres_reindex", description: "重建 PostgreSQL 表索引", engines: POSTGRES, required: &[CONNECTION, OBJECT], task: Some("reindex") },
    Tool { name: "db_sqlserver_check", description: "检查 SQL Server 数据库", engines: SERVER, required: &[CONNECTION], task: Some("check") },
    Tool { name: "db_sqlserver_analyze", description: "更新 SQL Server 表统计信息", engines: SERVER, required: &[CONNECTION, OBJECT], task: Some("analyze") },
    Tool { name: "db_sqlserver_reorganize", description: "重组 SQL Server 表索引", engines: SERVER, required: &[CONNECTION, OBJECT], task: Some("reorganize") },
    Tool { name: "db_mongodb_validate", description: "验证 MongoDB 集合", engines: MONGO, required: &[CONNECTION, OBJECT], task: Some("validate") },
    Tool { name: "db_mongodb_create_index", description: "创建 MongoDB 索引", engines: MONGO, required: &[CONNECTION, OBJECT, "keys"], task: Some("create_index") },
    Tool { name: "db_mongodb_drop", description: "删除 MongoDB 集合及内容", engines: MONGO, required: &[CONNECTION, OBJECT], task: Some("drop") },
    Tool { name: "db_redis_expire", description: "为 Redis 键设置一小时有效期", engines: REDIS, required: &[CONNECTION, OBJECT], task: Some("expire") },
    Tool { name: "db_redis_delete", description: "删除 Redis 键", engines: REDIS, required: &[CONNECTION, OBJECT], task: Some("delete") },
];

impl Tool {
    fn supports(&self, target: &Target) -> bool {
        let engine = serde_json::to_value(target.engine).expect("engine serializes");
        self.engines.is_empty() || engine.as_str().is_some_and(|engine| self.engines.contains(&engine))
    }

    fn schema(&self) -> Value {
        let mut properties = serde_json::Map::new();
        properties.insert(CONNECTION.into(), json!({"type":"string","description":"ID from db_connections"}));
        if self.required.contains(&OBJECT) {
            properties.insert(OBJECT.into(), json!({
                "type":"object", "description":"Use an object returned by db_catalog",
                "properties":{"schema":{"type":"string"},"name":{"type":"string"},"kind":{"type":"string"},"key_token":{"type":"string"}},
                "required":["schema","name","kind"],"additionalProperties":false
            }));
        }
        for (name, schema) in [
            ("values", json!({"type":"string","description":"JSON object of SQLite column values"})),
            ("keys", json!({"type":"string","description":"MongoDB index keys as a JSON object"})),
            ("text", json!({"type":"string","description":"SQL, MongoDB JSON or Redis command"})),
        ] {
            if self.required.contains(&name) { properties.insert(name.into(), schema); }
        }
        if matches!(self.name, "db_browse" | "db_export_csv") {
            properties.insert("offset".into(), json!({"type":"integer","minimum":0}));
            properties.insert("limit".into(), json!({"type":"integer","minimum":1,"maximum":200}));
        }
        if self.name == "db_catalog" {
            properties.insert("cursor".into(), json!({"type":"string","description":"next_cursor from Redis catalog"}));
        }
        json!({"type":"object","properties":properties,"required":self.required,"additionalProperties":false})
    }

    fn operation(&self, args: &Value, app_dir: PathBuf) -> Result<Operation, String> {
        let object = &args[OBJECT];
        let required_string = |name: &str| args[name].as_str().filter(|s| !s.trim().is_empty())
            .map(str::to_owned).ok_or_else(|| format!("缺少参数 {name}"));
        let mut value = match self.name {
            "db_catalog" => json!({"action":"catalog","cursor":args["cursor"]}),
            "db_browse" | "db_export_csv" => json!({"action":"browse","object":object,"offset":args.get("offset").cloned().unwrap_or(json!(0)),
                "limit":args.get("limit").cloned().unwrap_or(json!(50))}),
            "db_structure" => json!({"action":"structure","object":object}),
            "db_insert" => json!({"action":"insert","object":object,"values":required_string("values")?}),
            "db_sql" | "db_mongodb_command" | "db_redis_command" => json!({"action":"query","text":required_string("text")?}),
            _ => json!({"action":"maintain","task":self.task,"object":if self.required.contains(&OBJECT) { object } else { &Value::Null }}),
        };
        if self.name == "db_mongodb_create_index" { value["argument"] = json!(required_string("keys")?); }
        if self.name == "db_sqlite_backup" {
            let directory = app_dir.join("mcp-backups");
            fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
            value["argument"] = json!(directory.join(format!("{}.sqlite", Uuid::new_v4())));
        }
        if self.required.contains(&OBJECT) && !object.is_object() {
            return Err("缺少参数 object".into());
        }
        serde_json::from_value(value).map_err(|error| format!("无效参数：{error}"))
    }
}

#[derive(Default)]
pub(crate) struct Mcp {
    inner: Mutex<Inner>,
    audit_lock: Mutex<()>,
}

#[derive(Default)]
struct Inner {
    server: Option<Server>,
    grants: HashMap<Uuid, HashSet<String>>,
    audit: bool,
}

struct Server {
    stop: oneshot::Sender<()>,
    endpoint: String,
    token: String,
}

#[derive(Serialize)]
pub(crate) struct McpStatus {
    endpoint: Option<String>,
    token: Option<String>,
    audit: bool,
    audit_path: PathBuf,
    targets: Vec<Target>,
    permissions: &'static [Tool],
    grants: HashMap<Uuid, HashSet<String>>,
}

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_local_data_dir().map_err(|e| e.to_string())
}

fn audit_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("mcp-audit.jsonl"))
}

pub(crate) fn restore_audit(app: &AppHandle) -> Result<(), String> {
    let enabled = data_dir(app)?.join("mcp-audit.enabled").try_exists().map_err(|e| e.to_string())?;
    app.state::<Mcp>().inner.lock().map_err(|e| e.to_string())?.audit = enabled;
    Ok(())
}

#[tauri::command]
pub(crate) async fn mcp_status(app: AppHandle) -> Result<McpStatus, String> {
    let targets = app.state::<Sessions>().targets().await;
    let mcp = app.state::<Mcp>();
    let mut inner = mcp.inner.lock().map_err(|e| e.to_string())?;
    inner.grants.retain(|revision, _| targets.iter().any(|target| target.revision == *revision));
    Ok(McpStatus {
        endpoint: inner.server.as_ref().map(|server| server.endpoint.clone()),
        token: inner.server.as_ref().map(|server| server.token.clone()),
        audit: inner.audit,
        audit_path: audit_path(&app)?,
        targets,
        permissions: TOOLS,
        grants: inner.grants.clone(),
    })
}

#[tauri::command]
pub(crate) async fn mcp_start(app: AppHandle) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let address = listener.local_addr().map_err(|e| e.to_string())?;
    let (stop, stopped) = oneshot::channel();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    {
        let mcp = app.state::<Mcp>();
        let mut inner = mcp.inner.lock().map_err(|e| e.to_string())?;
        if inner.server.is_some() { return Ok(()); }
        inner.server = Some(Server { stop, endpoint: format!("http://{address}/mcp"), token: token.clone() });
    }
    let router = Router::new().route("/mcp", post(request))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(HttpState { app: app.clone(), host: address.to_string(), token: token.clone() });
    tauri::async_runtime::spawn(async move {
        let result = axum::serve(listener, router).with_graceful_shutdown(async { let _ = stopped.await; }).await;
        if let Err(error) = result { eprintln!("MCP server: {error}"); }
        if let Ok(mut inner) = app.state::<Mcp>().inner.lock() {
            if inner.server.as_ref().is_some_and(|server| server.token == token) {
                inner.server = None;
                inner.grants.clear();
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub(crate) fn mcp_stop(mcp: tauri::State<'_, Mcp>) -> Result<(), String> {
    let mut inner = mcp.inner.lock().map_err(|e| e.to_string())?;
    inner.grants.clear();
    if let Some(server) = inner.server.take() { let _ = server.stop.send(()); }
    Ok(())
}

#[tauri::command]
pub(crate) async fn mcp_grant(app: AppHandle, revision: Uuid, tool: String, allow: bool) -> Result<(), String> {
    let targets = app.state::<Sessions>().targets().await;
    let target = targets.iter().find(|target| target.revision == revision).ok_or("连接已变更，请刷新")?;
    let permission = TOOLS.iter().find(|entry| entry.name == tool && entry.supports(target))
        .ok_or("此连接不支持该权限")?;
    let mcp = app.state::<Mcp>();
    let mut inner = mcp.inner.lock().map_err(|e| e.to_string())?;
    if inner.server.is_none() { return Err("请先启动 MCP 服务".into()); }
    let grants = inner.grants.entry(revision).or_default();
    if allow { grants.insert(permission.name.into()); } else { grants.remove(permission.name); }
    Ok(())
}

#[tauri::command]
pub(crate) fn mcp_audit(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mcp = app.state::<Mcp>();
    let mut inner = mcp.inner.lock().map_err(|e| e.to_string())?;
    let marker = data_dir(&app)?.join("mcp-audit.enabled");
    if enabled {
        let path = audit_path(&app)?;
        fs::create_dir_all(data_dir(&app)?).map_err(|e| e.to_string())?;
        OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
        File::create(marker).map_err(|e| e.to_string())?;
    } else if let Err(error) = fs::remove_file(marker) {
        if error.kind() != std::io::ErrorKind::NotFound { return Err(error.to_string()); }
    }
    inner.audit = enabled;
    Ok(())
}

#[tauri::command]
pub(crate) fn mcp_audit_records(app: AppHandle) -> Result<Vec<Value>, String> {
    let mcp = app.state::<Mcp>();
    let _lock = mcp.audit_lock.lock().map_err(|e| e.to_string())?;
    let file = match File::open(audit_path(&app)?) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.to_string()),
    };
    let mut entries = VecDeque::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| e.to_string())?;
        if let Ok(value) = serde_json::from_str(&line) {
            if entries.len() == 100 { entries.pop_front(); }
            entries.push_back(value);
        }
    }
    Ok(entries.into_iter().rev().collect())
}

fn append_audit(app: &AppHandle, event: Value) -> Result<(), String> {
    let mcp = app.state::<Mcp>();
    let _lock = mcp.audit_lock.lock().map_err(|e| e.to_string())?;
    let mut file = OpenOptions::new().create(true).append(true).open(audit_path(app)?)
        .map_err(|error| format!("无法写入审计：{error}"))?;
    let line = serde_json::to_string(&event).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| format!("无法写入审计：{e}"))?;
    file.sync_data().map_err(|e| format!("无法同步审计：{e}"))
}

#[derive(Clone)]
struct HttpState {
    app: AppHandle,
    host: String,
    token: String,
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

async fn request(State(state): State<HttpState>, headers: HeaderMap, Json(request): Json<Value>) -> Response {
    if headers.contains_key(header::ORIGIN) || headers.get(header::HOST).and_then(|value| value.to_str().ok()) != Some(&state.host) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let expected = format!("Bearer {}", state.token);
    let authorized = headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()) == Some(&expected)
        && state.app.state::<Mcp>().inner.lock().ok().is_some_and(|inner|
            inner.server.as_ref().is_some_and(|server| server.token == state.token));
    if !authorized { return StatusCode::UNAUTHORIZED.into_response(); }

    let id = &request["id"];
    if request["jsonrpc"] != "2.0" || (request.get("id").is_some() && !id.is_string() && !id.is_number()) {
        return rpc_error(&Value::Null, -32600, "Invalid Request");
    }
    let Some(method) = request["method"].as_str() else { return rpc_error(id, -32600, "Invalid Request"); };
    if request.get("id").is_none() { return StatusCode::ACCEPTED.into_response(); }
    let params = &request["params"];
    let client = headers.get(header::USER_AGENT).and_then(|value| value.to_str().ok()).unwrap_or("MCP").chars().take(256).collect::<String>();
    let result = match method {
        "initialize" => {
            let version = params["protocolVersion"].as_str().filter(|version| VERSIONS.contains(version)).unwrap_or(VERSIONS[0]);
            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"3f-db-client","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut tools = vec![json!({"name":"db_connections","description":"List desktop connections with active agent grants","inputSchema":{"type":"object","additionalProperties":false}})];
            tools.extend(TOOLS.iter().map(|tool| json!({"name":tool.name,"description":tool.description,"inputSchema":tool.schema()})));
            json!({"tools":tools})
        }
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let started = Instant::now();
            let call_id = Uuid::new_v4();
            let audit = match state.app.state::<Mcp>().inner.lock() {
                Ok(inner) => inner.audit,
                Err(_) => return tool_result(id, Err("无法读取审计设置".into())),
            };
            if audit {
                let entry = json!({"id":call_id,"phase":"started","time":chrono::Utc::now().to_rfc3339(),"client":client,"tool":name,"arguments":args});
                if let Err(error) = append_audit(&state.app, entry) { return tool_result(id, Err(error)); }
            }
            let mut outcome = call(&state, name, &args).await;
            if audit {
                let detail = outcome.as_ref().map(|value| json!({
                    "rows": value["rows"].as_array().map(Vec::len), "rowCount":value["rowCount"], "affected":value["affected"],
                    "truncated":value["truncated"], "objects":value["objects"].as_array().map(Vec::len),
                    "items":value.as_array().map(Vec::len)
                })).unwrap_or_else(|error| json!({"error":error}));
                let entry = json!({"id":call_id,"phase":"finished","time":chrono::Utc::now().to_rfc3339(),"client":client,"tool":name,
                    "arguments":args,"elapsedMs":started.elapsed().as_millis(),"success":outcome.is_ok(),"detail":detail});
                if let Err(error) = append_audit(&state.app, entry) {
                    outcome = Err(format!("操作已结束，记录审计结果失败，请先核对数据库：{error}"));
                }
            }
            return tool_result(id, outcome);
        }
        _ => return rpc_error(id, -32601, "Method not found"),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

fn tool_result(id: &Value, result: Result<Value, String>) -> Response {
    let result = match result {
        Ok(value) => json!({"content":[{"type":"text","text":value.to_string()}]}),
        Err(error) => json!({"isError":true,"content":[{"type":"text","text":error}]}),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

async fn call(state: &HttpState, name: &str, args: &Value) -> Result<Value, String> {
    let sessions = state.app.state::<Sessions>();
    let targets = sessions.targets().await;
    let mcp = state.app.state::<Mcp>();
    let grants = {
        let inner = mcp.inner.lock().map_err(|e| e.to_string())?;
        if !inner.server.as_ref().is_some_and(|server| server.token == state.token) {
            return Err("MCP 服务已停止".into());
        }
        inner.grants.clone()
    };
    if name == "db_connections" {
        return Ok(json!(targets.iter().filter_map(|target| {
            let allowed = grants.get(&target.revision).filter(|allowed| !allowed.is_empty())?;
            Some(json!({"id":target.id,"engine":target.engine,"database":target.database,"tools":allowed}))
        }).collect::<Vec<_>>()));
    }
    let tool = TOOLS.iter().find(|tool| tool.name == name).ok_or("未知 MCP 工具")?;
    let allowed_fields = tool.schema();
    if !args.as_object().is_some_and(|args| args.keys().all(|key| allowed_fields["properties"].get(key).is_some())) {
        return Err("工具参数包含未声明的字段".into());
    }
    let id = args[CONNECTION].as_str().ok_or("缺少 connection_id")?;
    let target = targets.iter().find(|target| target.id == id).ok_or("连接不存在或已断开")?;
    if !grants.get(&target.revision).is_some_and(|allowed| allowed.contains(name)) {
        return Err("权限未授予，请在桌面端逐项授权".into());
    }
    if !tool.supports(target) { return Err("此连接不支持该操作".into()); }
    if name == "db_list_databases" {
        return Ok(json!(sessions.agent_databases(id, target.revision).await?));
    }
    if target.database.is_none() { return Err("请先在桌面端选择数据库".into()); }
    let operation = tool.operation(args, data_dir(&state.app)?)?;
    let result = sessions.agent_operation(id, target.revision, operation).await?;
    let result = serde_json::to_value(result).map_err(|e| e.to_string())?;
    if name == "db_export_csv" {
        let columns = result["columns"].as_array().ok_or("数据库未返回列定义")?;
        let rows = result["rows"].as_array().ok_or("数据库未返回数据行")?;
        let csv = std::iter::once(columns).chain(rows.iter().filter_map(Value::as_array))
            .map(|row| row.iter().map(csv_cell).collect::<Vec<_>>().join(","))
            .collect::<Vec<_>>().join("\r\n");
        return Ok(json!({"csv":csv,"rowCount":rows.len(),"truncated":result["truncated"]}));
    }
    Ok(result)
}

fn csv_cell(cell: &Value) -> String {
    let text = match cell {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        value => value.to_string(),
    };
    format!("\"{}\"", text.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_have_separate_names_and_fixed_maintenance_actions() {
        let mut names = HashSet::new();
        for tool in TOOLS {
            assert!(names.insert(tool.name));
            assert_eq!(tool.schema()["required"][0], CONNECTION);
        }
        let tool = TOOLS.iter().find(|tool| tool.name == "db_redis_expire").unwrap();
        assert!(!tool.supports(&Target { id: "test".into(), engine: crate::db::Engine::Sqlite,
            database: Some("main".into()), revision: Uuid::new_v4() }));
        let operation = tool.operation(&json!({"connection_id":"test","task":"delete",
            "object":{"schema":"","name":"key","kind":"key"}}), PathBuf::new()).unwrap();
        assert!(matches!(operation, Operation::Maintain { task, .. } if task == "expire"));
        assert_eq!(csv_cell(&json!("a,\"b")), "\"a,\"\"b\"");
    }
}
