fn main() {
    // Use rusqlite's bundled bindings and link our SQLite3MultipleCiphers build.
    cc::Build::new()
        .file(sqlite3mc_src::source_dir().join(sqlite3mc_src::SOURCE_FILE))
        .define("SQLITE_THREADSAFE", "1")
        .define("SQLITE_ENABLE_FTS5", None)
        .define("SQLITE_ENABLE_RTREE", None)
        .define("SQLITE_ENABLE_STAT4", None)
        .define("SQLITE_ENABLE_COLUMN_METADATA", None)
        .define("SQLITE_TEMP_STORE", "3")
        .warnings(false)
        .compile("sqlite3mc");
    tauri_build::build();
}
