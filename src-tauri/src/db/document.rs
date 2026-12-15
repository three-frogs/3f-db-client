use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::TryStreamExt;
use mongodb::{bson::{doc, Bson, Document}, options::{ClientOptions, FindOptions}, Client, Database};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use redis::aio::MultiplexedConnection;
use serde_json::{json, Value};

use super::{binary, required_object, unknown_task, Catalog, DbObject, Grid, Operation, Profile, Response, PAGE_MAX};

fn authority(profile: &Profile) -> String {
    if profile.username.is_empty() && profile.password.is_empty() {
        return String::new();
    }
    format!("{}:{}@", utf8_percent_encode(&profile.username, NON_ALPHANUMERIC), utf8_percent_encode(&profile.password, NON_ALPHANUMERIC))
}

fn uri_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_owned() }
}

pub(super) async fn open_mongo(profile: &Profile, database: Option<&str>) -> Result<(Database, Option<String>)> {
    let uri = if profile.uri.is_empty() {
        format!("mongodb://{}{}:{}/{}?tls={}", authority(profile), uri_host(&profile.host), profile.port(27017), utf8_percent_encode(&profile.database, NON_ALPHANUMERIC), profile.tls)
    } else { profile.uri.clone() };
    let mut options = ClientOptions::parse(&uri).await?;
    options.app_name = Some("3f-db-client".into());
    let database = database.or_else(|| (!profile.database.is_empty()).then_some(profile.database.as_str()))
        .or(options.default_database.as_deref()).map(str::to_owned);
    let db = Client::with_options(options)?.database(database.as_deref().unwrap_or("admin"));
    db.run_command(doc! { "ping": 1 }).await?;
    Ok((db, database))
}

pub(super) async fn open_redis(profile: &Profile) -> Result<(MultiplexedConnection, String)> {
    let uri = if profile.uri.is_empty() {
        let db = if profile.database.is_empty() { 0 } else { profile.database.parse::<u32>().context("Redis 数据库编号必须是非负整数")? };
        let scheme = if profile.tls { "rediss" } else { "redis" };
        format!("{scheme}://{}{}:{}/{db}", authority(profile), uri_host(&profile.host), profile.port(6379))
    } else { profile.uri.clone() };
    let mut options = redis::Client::open(uri)?.get_connection_info().clone();
    if !profile.database.is_empty() {
        options.redis.db = i64::from(profile.database.parse::<u32>().context("Redis 数据库编号必须是非负整数")?);
    }
    let database = options.redis.db.to_string();
    let client = redis::Client::open(options)?;
    let mut conn = client.get_multiplexed_async_connection().await?;
    redis::cmd("PING").query_async::<String>(&mut conn).await?;
    Ok((conn, database))
}

pub(super) async fn redis_databases(conn: &MultiplexedConnection) -> Result<Vec<String>> {
    let mut conn = conn.clone();
    let cluster: redis::RedisResult<String> = redis::cmd("INFO").arg("cluster").query_async(&mut conn).await;
    if cluster.is_ok_and(|info| info.lines().any(|line| line == "cluster_enabled:1")) {
        return Ok(vec!["0".into()]);
    }
    let config: redis::RedisResult<std::collections::HashMap<String, u32>> =
        redis::cmd("CONFIG").arg("GET").arg("databases").query_async(&mut conn).await;
    if let Some(count) = config.ok().and_then(|values| values.get("databases").copied()).filter(|count| *count <= 65_536) {
        return Ok((0..count).map(|index| index.to_string()).collect());
    }
    let info: String = redis::cmd("INFO").arg("keyspace").query_async(&mut conn).await?;
    Ok(info.lines().filter_map(|line| {
        let (name, _) = line.split_once(':')?;
        name.strip_prefix("db")?.parse::<u32>().ok().map(|index| index.to_string())
    }).collect())
}

fn json_value(value: Bson) -> Value {
    match value {
        Bson::Double(v) => json!(v),
        Bson::String(v) => json!(v),
        Bson::Boolean(v) => json!(v),
        Bson::Int32(v) => json!(v),
        Bson::Int64(v) => json!(v.to_string()),
        Bson::DateTime(v) => json!(v.try_to_rfc3339_string().unwrap_or_else(|_| v.to_string())),
        Bson::ObjectId(v) => json!(v.to_hex()),
        Bson::Binary(v) => binary(&v.bytes),
        Bson::Null => Value::Null,
        other => serde_json::to_value(&other).unwrap_or_else(|_| json!(other.to_string())),
    }
}

fn document_grid(documents: impl IntoIterator<Item = Document>) -> Grid {
    let docs: Vec<_> = documents.into_iter().collect();
    let mut grid = Grid::columns(&["_id", "document"]);
    grid.rows = docs.into_iter().map(|doc| {
        let id = doc.get("_id").cloned().map(json_value).unwrap_or(Value::Null);
        vec![id, json!(doc)]
    }).collect();
    grid
}

pub(super) async fn mongo(db: &Database, op: Operation) -> Result<Response> {
    match op {
        Operation::Insert { .. } => bail!("请使用命令编辑器写入 MongoDB"),
        Operation::Catalog { .. } => {
            let names = db.list_collection_names().await?;
            Ok(Response::Catalog(Catalog::all(names.into_iter().map(|name| DbObject::new(db.name(), name, "collection")).collect())))
        }
        Operation::Browse { object, offset, limit } => {
            let mut cursor = db.collection::<Document>(&object.name).find(doc! {}).with_options(FindOptions::builder().sort(doc! { "_id": 1 }).skip(offset as u64).limit((limit + 1) as i64).build()).await?;
            let mut docs = Vec::new();
            while let Some(doc) = cursor.try_next().await? { docs.push(doc); }
            let mut grid = document_grid(docs);
            grid.limit(limit as usize);
            Ok(Response::Data(grid))
        }
        Operation::Structure { object } => {
            let mut grid = Grid::columns(&["collection", "indexes"]);
            let indexes = db.collection::<Document>(&object.name).list_indexes().await?.try_collect::<Vec<_>>().await?;
            grid.rows = indexes.into_iter().map(|index| vec![json!(object.name), json!(index)]) .collect();
            Ok(Response::Data(grid))
        }
        Operation::Query { text } => {
            let command: Document = serde_json::from_str(&text).context("MongoDB 命令必须是 JSON 文档")?;
            if matches!(command.keys().next().map(String::as_str), Some("find" | "aggregate")) {
                let mut cursor = db.run_cursor_command(command).await?;
                let mut documents = Vec::new();
                while documents.len() <= super::QUERY_MAX {
                    let Some(doc) = cursor.try_next().await? else { break };
                    documents.push(doc);
                }
                let mut grid = document_grid(documents);
                grid.limit(super::QUERY_MAX);
                Ok(Response::Data(grid))
            } else {
                let result = db.run_command(command).await?;
                Ok(Response::Data(document_grid([result])))
            }
        }
        Operation::Maintain { task, object, argument } => {
            let object = required_object(object)?;
            match task.as_str() {
                "validate" => {
                    let result = db.run_command(doc! { "validate": &object.name }).await?;
                    Ok(Response::Data(document_grid([result])))
                }
                "drop" => {
                    db.collection::<Document>(&object.name).drop().await?;
                    let mut grid = Grid::columns(&["dropped"]);
                    grid.rows.push(vec![json!(object.name)]);
                    Ok(Response::Data(grid))
                }
                "create_index" => {
                    let key: Document = serde_json::from_str(argument.as_deref().context("请填写索引键 JSON")?)?;
                    let model = mongodb::IndexModel::builder().keys(key).build();
                    let name = db.collection::<Document>(&object.name).create_index(model).await?.index_name;
                    let mut grid = Grid::columns(&["index_name"]);
                    grid.rows.push(vec![json!(name)]);
                    Ok(Response::Data(grid))
                }
                _ => Err(unknown_task(&task)),
            }
        }
    }
}

fn redis_key(object: &DbObject) -> Result<Vec<u8>> {
    match &object.key_token {
        Some(token) => Ok(STANDARD.decode(token).context("Redis 键格式无效")?),
        None => Ok(object.name.as_bytes().to_vec()),
    }
}

fn redis_bytes(bytes: &[u8]) -> Value {
    std::str::from_utf8(bytes).map_or_else(|_| binary(bytes), |text| json!(text))
}

fn redis_value(value: redis::Value) -> Value {
    use redis::Value::*;
    match value {
        Nil => Value::Null,
        Int(n) => json!(n.to_string()),
        BulkString(bytes) => redis_bytes(&bytes),
        Array(items) | Set(items) => json!(items.into_iter().map(redis_value).collect::<Vec<_>>()),
        SimpleString(text) | VerbatimString { text, .. } => json!(text),
        Okay => json!("OK"),
        Map(pairs) => json!(pairs.into_iter().map(|(key, value)| [redis_value(key), redis_value(value)]).collect::<Vec<_>>()),
        Attribute { data, .. } => redis_value(*data),
        Double(n) => json!(n),
        Boolean(v) => json!(v),
        BigNumber(n) => json!(n.to_string()),
        other => json!(format!("{other:?}")),
    }
}

fn redis_command(text: &str) -> Result<redis::Cmd> {
    let parts: Vec<String> = if text.trim_start().starts_with('[') {
        serde_json::from_str(text).context("Redis 命令数组必须由 JSON 字符串组成")?
    } else {
        text.split_whitespace().map(str::to_owned).collect()
    };
    let Some((name, args)) = parts.split_first() else { bail!("请填写 Redis 命令") };
    if name.is_empty() { bail!("请填写 Redis 命令") }
    let mut command = redis::cmd(name);
    command.arg(args);
    Ok(command)
}

pub(super) async fn redis(mut conn: MultiplexedConnection, op: Operation) -> Result<Response> {
    match op {
        Operation::Insert { .. } => bail!("请使用命令编辑器写入 Redis"),
        Operation::Catalog { cursor } => {
            let cursor = cursor.as_deref().unwrap_or("0").parse::<u64>().context("Redis 游标无效")?;
            let (next, keys): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN").arg(cursor).arg("COUNT").arg(PAGE_MAX).query_async(&mut conn).await?;
            let objects = keys.into_iter().map(|key| {
                let token = STANDARD.encode(&key);
                let name = String::from_utf8(key).unwrap_or_else(|_| format!("Base64: {token}"));
                DbObject { key_token: Some(token), ..DbObject::new("", name, "key") }
            }).collect();
            Ok(Response::Catalog(Catalog { objects, next_cursor: (next != 0).then(|| next.to_string()) }))
        }
        Operation::Browse { object, .. } => {
            let key = redis_key(&object)?;
            let key_type: String = redis::cmd("TYPE").arg(&key).query_async(&mut conn).await?;
            let ttl: i64 = redis::cmd("TTL").arg(&key).query_async(&mut conn).await?;
            let mut command = match key_type.as_str() {
                "string" => { let mut cmd = redis::cmd("GET"); cmd.arg(&key); Some(cmd) }
                "list" => { let mut cmd = redis::cmd("LRANGE"); cmd.arg(&key).arg(0).arg(PAGE_MAX - 1); Some(cmd) }
                "zset" => { let mut cmd = redis::cmd("ZRANGE"); cmd.arg(&key).arg(0).arg(PAGE_MAX - 1).arg("WITHSCORES"); Some(cmd) }
                "set" | "hash" => {
                    let mut cmd = redis::cmd(if key_type == "set" { "SSCAN" } else { "HSCAN" });
                    cmd.arg(&key).arg(0).arg("COUNT").arg(PAGE_MAX);
                    Some(cmd)
                }
                "stream" => { let mut cmd = redis::cmd("XRANGE"); cmd.arg(&key).arg("-").arg("+").arg("COUNT").arg(PAGE_MAX); Some(cmd) }
                _ => None,
            };
            let value = match command.as_mut() {
                Some(cmd) => redis_value(cmd.query_async(&mut conn).await?),
                None => Value::Null,
            };
            let mut grid = Grid::columns(&["key", "type", "ttl_seconds", "preview"]);
            grid.rows.push(vec![redis_bytes(&key), json!(key_type), json!(ttl), value]);
            Ok(Response::Data(grid))
        }
        Operation::Structure { .. } => bail!("Redis 键没有表结构"),
        Operation::Query { text } => {
            let value = redis_command(&text)?.query_async(&mut conn).await?;
            let mut grid = Grid::columns(&["result"]);
            grid.rows.push(vec![redis_value(value)]);
            Ok(Response::Data(grid))
        }
        Operation::Maintain { task, object, .. } => {
            let key = redis_key(&required_object(object)?)?;
            let affected: u64 = match task.as_str() {
                "delete" => redis::cmd("DEL").arg(&key).query_async(&mut conn).await?,
                "expire" => redis::cmd("EXPIRE").arg(&key).arg(3600).query_async(&mut conn).await?,
                _ => return Err(unknown_task(&task)),
            };
            Ok(Response::Data(Grid { affected: Some(affected), ..Grid::default() }))
        }
    }
}
