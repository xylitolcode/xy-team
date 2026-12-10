use crate::error::{AppError, ErrorCode, Result};
use crate::util::now_ts;
use rusqlite::{params, Connection};
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

/// 占位多久还没落地，就认为是上次进程被杀，允许接管
pub const TAKEOVER_AFTER_SECS: i64 = 60;
/// 同一个 request-id 的重复请求最多等这么久
const WAIT_BUDGET: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

/// 占位成功返回 None；命中已完成的历史请求返回首次结果
pub fn reserve(
    db_path: &Path,
    actor: &str,
    request_id: &str,
    command: &str,
) -> Result<Option<Value>> {
    let deadline = Instant::now() + WAIT_BUDGET;
    loop {
        let conn = crate::db::open(db_path)?;
        let claimed = conn.execute(
            "INSERT OR IGNORE INTO idempotency (actor, request_id, command, result_json, created_at)
             VALUES (?1, ?2, ?3, '', ?4)",
            params![actor, request_id, command, now_ts()],
        )?;
        if claimed == 1 {
            return Ok(None);
        }

        let row: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT command, result_json, created_at FROM idempotency
                 WHERE actor = ?1 AND request_id = ?2",
                params![actor, request_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();

        let (stored_command, result_json, created_at) = match row {
            Some(row) => row,
            // 刚被别人删掉（接管方赢了），再试一次
            None => continue,
        };

        if stored_command != command {
            return Err(AppError::new(
                ErrorCode::RequestIdConflict,
                format!("request-id {request_id} 已经用在 {stored_command} 上，不能复用到 {command}"),
            ));
        }

        if !result_json.is_empty() {
            let cached = serde_json::from_str(&result_json).unwrap_or(Value::Null);
            return Ok(Some(cached));
        }

        if now_ts() - created_at > TAKEOVER_AFTER_SECS {
            // 上次执行没落地（进程被杀），接管这条占位
            conn.execute(
                "UPDATE idempotency SET created_at = ?1 WHERE actor = ?2 AND request_id = ?3",
                params![now_ts(), actor, request_id],
            )?;
            return Ok(None);
        }

        if Instant::now() >= deadline {
            return Err(AppError::new(
                ErrorCode::RequestInProgress,
                format!("request-id {request_id} 正在被另一个进程执行，等待超时"),
            ));
        }

        drop(conn);
        std::thread::sleep(POLL);
    }
}

pub fn complete(db_path: &Path, actor: &str, request_id: &str, data: &Value) -> Result<()> {
    let conn = crate::db::open(db_path)?;
    conn.execute(
        "UPDATE idempotency SET result_json = ?1, created_at = ?2
         WHERE actor = ?3 AND request_id = ?4",
        params![data.to_string(), now_ts(), actor, request_id],
    )?;
    Ok(())
}

/// 执行失败就把占位撤掉，同一个 request-id 允许重试
pub fn abandon(db_path: &Path, actor: &str, request_id: &str) -> Result<()> {
    let conn = crate::db::open(db_path)?;
    conn.execute(
        "DELETE FROM idempotency WHERE actor = ?1 AND request_id = ?2 AND result_json = ''",
        params![actor, request_id],
    )?;
    Ok(())
}

/// 清理过期键，返回删掉的行数
pub fn purge(conn: &Connection, older_than_secs: i64) -> Result<i64> {
    let cutoff = now_ts() - older_than_secs.max(0);
    Ok(conn.execute("DELETE FROM idempotency WHERE created_at < ?1", params![cutoff])? as i64)
}