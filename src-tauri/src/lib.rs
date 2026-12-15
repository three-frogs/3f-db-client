mod db;
mod mcp;

use tauri_plugin_dialog::DialogExt;

#[tauri::command]
async fn pick_sqlite_file(
    window: tauri::WebviewWindow,
) -> Result<Option<std::path::PathBuf>, String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    window.dialog().file()
        .set_parent(&window)
        .set_title("选择 SQLite 数据库")
        .add_filter("SQLite 数据库", &["sqlite", "sqlite3", "db", "db3", "s3db"])
        .add_filter("所有文件", &["*"])
        .pick_file(move |file| { let _ = send.send(file); });
    let file = receive.await.map_err(|_| "无法打开文件选择器")?;
    file.map(|path| path.into_path().map_err(|error| error.to_string())).transpose()
}

fn legacy_config_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    use tauri::Manager;
    app.path().app_local_data_dir()
        .map(|dir| dir.join("config.sqlite"))
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn legacy_config_exists(app: tauri::AppHandle) -> Result<bool, String> {
    legacy_config_path(&app)?.try_exists().map_err(|error| error.to_string())
}

#[tauri::command]
async fn import_legacy_profiles(app: tauri::AppHandle, password: String) -> Result<Vec<db::SavedProfile>, String> {
    let path = legacy_config_path(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        db::sqlite::read_legacy_profiles(&path, &password)
            .map_err(|_| "无法读取旧版连接配置，请检查旧版配置库密码".to_owned())
    }).await.map_err(|error| error.to_string())?
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // The database drivers enable both providers. Choose one before opening TLS connections.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(mcp::Mcp::default())
        .manage(db::Sessions::default())
        .setup(|app| {
            mcp::restore_audit(app.handle()).map_err(std::io::Error::other)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            pick_sqlite_file,
            mcp::mcp_status,
            mcp::mcp_start,
            mcp::mcp_stop,
            mcp::mcp_grant,
            mcp::mcp_audit,
            mcp::mcp_audit_records,
            legacy_config_exists,
            import_legacy_profiles,
            db::db_connect,
            db::db_disconnect,
            db::db_databases,
            db::db_operation
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
