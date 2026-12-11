use crate::error::Result;
use crate::util::now_ts;
use rusqlite::{params, Connection};
use serde_json::Value;

/// 追加一条事件，返回事件序号。
/// 必须与业务状态更新处于同一个事务中调用。
pub fn append(
    conn: &Connection,
    event_type: &str,
    actor: &str,
    entity_type: &str,
    entity_id: &str,
    payload: Value,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO events (event_uuid, type, actor, entity_type, entity_id, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            event_type,
            actor,
            entity_type,
            entity_id,
            payload.to_string(),
            now_ts()
        ],
    )?;
    // 写事件 = 有新活儿，顺手把正在 wait 的人叫起来。
    // 放在事务里摸文件，回滚只会多叫醒一次（无害），不会漏叫。
    // 内存库（路径形如 ":memory:"）没有目录可放唤醒文件，直接跳过。
    if let Some(raw) = conn.path() {
        let path = std::path::Path::new(raw);
        if !path.to_string_lossy().starts_with(':') {
            crate::db::touch_wake(path);
        }
    }
    Ok(conn.last_insert_rowid())
}

/// 为指定 Agent 生成通知（去重、跳过空值）
pub fn notify(conn: &Connection, event_id: i64, recipients: &[String]) -> Result<()> {
    let now = now_ts();
    let mut seen = std::collections::HashSet::new();
    for recipient in recipients {
        if recipient.is_empty() || !seen.insert(recipient.as_str()) {
            continue;
        }
        conn.execute(
            "INSERT INTO notifications (id, event_id, recipient, status, created_at)
             VALUES (?1, ?2, ?3, 'pending', ?4)",
            params![uuid::Uuid::new_v4().to_string(), event_id, recipient, now],
        )?;
    }
    Ok(())
}

/// 某条事件已经投递给该 Agent 了（`wait` 拿到一条、尾巴带出来一条都算）。
/// 只动 `pending` 行，重复调用无副作用；`inbox` 的「未处理」就靠这个字段，
/// 否则通知会一直挂在 pending，尾巴说看过了、收件箱说还没看。
pub fn acknowledge_one(conn: &Connection, recipient: &str, event_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE notifications SET status = 'acknowledged', acknowledged_at = ?1
         WHERE recipient = ?2 AND event_id = ?3 AND status = 'pending'",
        params![now_ts(), recipient, event_id],
    )?;
    Ok(())
}