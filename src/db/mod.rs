use crate::error::Result;
use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;

pub mod migrate;

/// 打开（必要时创建）数据库，并应用统一的 PRAGMA
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(path)?;
    apply_pragmas(&conn)?;
    Ok(conn)
}

/// 打开并保证 schema 是最新的。
///
/// 换了新二进制、库还是旧版本时，连"只读"命令（render / task list）也会缺表，
/// 所以凡是要读业务表的连接都走这里：迁移幂等，已经最新时只多一次 pragma 读。
pub fn open_migrated(path: &Path) -> Result<Connection> {
    let mut conn = open(path)?;
    if migrate::current_version(&conn)? < migrate::latest_version() {
        migrate::migrate(&mut conn)?;
    }
    Ok(conn)
}

/// 只读连接。wait 每轮轮询都用新的短连接，避免长连接持有读事务
pub fn open_readonly(path: &Path) -> Result<Connection> {
    use rusqlite::OpenFlags;
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    Ok(conn)
}

pub fn apply_pragmas(conn: &Connection) -> Result<()> {
    // journal_mode 会返回一行结果，必须用 query_row 而不是 pragma_update
    let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

/// 唤醒文件的路径：和库放一起，`state/wake`
pub fn wake_path(db_path: &Path) -> std::path::PathBuf {
    db_path.parent().unwrap_or_else(|| Path::new(".")).join("wake")
}

/// 有事件落库就摸一下唤醒文件。
///
/// `wait` 靠它的 mtime 变化提前醒来，不必等满一个轮询周期。用文件而不是队列/管道，
/// 是因为它天然跨进程、崩溃即失效、不需要清理：最坏情况就是「这次没提前醒」，
/// 退化成按 interval 轮询，不会丢事件。
pub fn touch_wake(db_path: &Path) {
    let path = wake_path(db_path);
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|file| file.set_modified(std::time::SystemTime::now()));
}

pub fn table_names(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn trigger_names(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn row_count(conn: &Connection, table: &str) -> Result<i64> {
    let quoted = table.replace('"', "\"\"");
    let sql = format!("SELECT COUNT(*) FROM \"{quoted}\"");
    Ok(conn.query_row(&sql, [], |r| r.get(0))?)
}