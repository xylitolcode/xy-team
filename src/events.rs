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