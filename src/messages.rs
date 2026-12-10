use crate::agents::{self, Agent};
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::tasks;
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

pub const TYPES: &[&str] = &[
    "request",
    "question",
    "response",
    "notification",
    "blocker",
    "handoff",
    "review",
];

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: String,
    pub code: String,
    pub from_agent: String,
    pub from_name: Option<String>,
    pub to_agent: String,
    pub to_name: Option<String>,
    pub task_id: Option<String>,
    pub task_code: Option<String>,
    #[serde(rename = "type")]
    pub msg_type: String,
    pub subject: String,
    pub body: String,
    pub status: String,
    pub parent_id: Option<String>,
    pub created_at: i64,
    pub replied_at: Option<i64>,
}

const COLS: &str = "m.id, m.code, m.from_agent,
                    (SELECT name FROM agents WHERE agents.id = m.from_agent) AS from_name,
                    m.to_agent,
                    (SELECT name FROM agents WHERE agents.id = m.to_agent) AS to_name,
                    m.task_id,
                    (SELECT code FROM tasks WHERE tasks.id = m.task_id) AS task_code,
                    m.type, m.subject, m.body, m.status, m.parent_id, m.created_at, m.replied_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get(0)?,
        code: row.get(1)?,
        from_agent: row.get(2)?,
        from_name: row.get(3)?,
        to_agent: row.get(4)?,
        to_name: row.get(5)?,
        task_id: row.get(6)?,
        task_code: row.get(7)?,
        msg_type: row.get(8)?,
        subject: row.get(9)?,
        body: row.get(10)?,
        status: row.get(11)?,
        parent_id: row.get(12)?,
        created_at: row.get(13)?,
        replied_at: row.get(14)?,
    })
}

pub fn get(conn: &Connection, reference: &str) -> Result<Message> {
    let sql = format!("SELECT {COLS} FROM messages m WHERE m.code = ?1 OR m.id = ?1");
    conn.query_row(&sql, params![reference], from_row)
        .optional()?
        .ok_or_else(|| AppError::new(ErrorCode::MessageNotFound, format!("消息 {reference} 不存在")))
}

pub fn list(
    conn: &Connection,
    actor: &Agent,
    unread_only: bool,
    task_ref: Option<&str>,
) -> Result<Vec<Message>> {
    let mut sql = format!(
        "SELECT {COLS} FROM messages m
         WHERE (m.to_agent = ?1 OR m.from_agent = ?1)"
    );
    if unread_only {
        sql.push_str(" AND m.to_agent = ?1 AND m.status = 'pending'");
    }
    if task_ref.is_some() {
        sql.push_str(" AND m.task_id = (SELECT id FROM tasks WHERE code = ?2 OR id = ?2)");
    }
    sql.push_str(" ORDER BY m.created_at DESC, m.code DESC");

    let mut stmt = conn.prepare(&sql)?;
    let rows = match task_ref {
        Some(t) => {
            let rows = stmt.query_map(params![actor.id, t], from_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
        None => {
            let rows = stmt.query_map(params![actor.id], from_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
    };
    Ok(rows)
}

fn next_code(conn: &Connection) -> Result<String> {
    conn.execute("UPDATE counters SET value = value + 1 WHERE name = 'message'", [])?;
    let value: i64 =
        conn.query_row("SELECT value FROM counters WHERE name = 'message'", [], |r| r.get(0))?;
    Ok(format!("MSG-{value:03}"))
}

pub fn send(
    conn: &mut Connection,
    actor: &Agent,
    to_name: &str,
    msg_type: &str,
    task_ref: Option<&str>,
    subject: &str,
    body: &str,
) -> Result<Message> {
    if !TYPES.contains(&msg_type) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("消息类型必须是 {} 之一", TYPES.join(" / ")),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let recipient = agents::find_by_name(&tx, to_name)?
        .ok_or_else(|| AppError::new(ErrorCode::AgentNotFound, format!("Agent {to_name} 不存在")))?;
    if recipient.id == actor.id {
        return Err(AppError::new(ErrorCode::Usage, "不能给自己发消息"));
    }

    let task_id = match task_ref {
        Some(reference) => Some(tasks::get(&tx, reference)?.id),
        None => None,
    };

    let code = next_code(&tx)?;
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO messages (id, code, from_agent, to_agent, task_id, type, subject, body, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9)",
        params![id, code, actor.id, recipient.id, task_id, msg_type, subject, body, now_ts()],
    )?;

    let event_id = events::append(
        &tx,
        "MESSAGE_CREATED",
        &actor.id,
        "message",
        &id,
        json!({"code": code, "to": recipient.id, "type": msg_type, "subject": subject}),
    )?;
    events::notify(&tx, event_id, std::slice::from_ref(&recipient.id))?;

    let message = get(&tx, &code)?;
    tx.commit()?;
    Ok(message)
}

pub fn reply(conn: &mut Connection, actor: &Agent, reference: &str, body: &str) -> Result<Message> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let original = get(&tx, reference)?;

    if original.from_agent != actor.id && original.to_agent != actor.id {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!("{} 不在 {} 的会话里", original.code, actor.name),
        ));
    }

    let target = if original.from_agent == actor.id {
        original.to_agent.clone()
    } else {
        original.from_agent.clone()
    };

    let code = next_code(&tx)?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ts();
    tx.execute(
        "INSERT INTO messages (id, code, from_agent, to_agent, task_id, type, subject, body, status, parent_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'response', ?6, ?7, 'pending', ?8, ?9)",
        params![id, code, actor.id, target, original.task_id, original.subject, body, original.id, now],
    )?;
    tx.execute(
        "UPDATE messages SET replied_at = ?1 WHERE id = ?2",
        params![now, original.id],
    )?;

    let event_id = events::append(
        &tx,
        "MESSAGE_REPLIED",
        &actor.id,
        "message",
        &original.id,
        json!({"code": original.code, "reply_code": code}),
    )?;
    events::notify(&tx, event_id, &[target])?;

    let message = get(&tx, &code)?;
    tx.commit()?;
    Ok(message)
}

pub fn ack(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Message> {
    transition(conn, actor, reference, "acknowledged", "MESSAGE_ACKNOWLEDGED", true)
}

pub fn resolve(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Message> {
    transition(conn, actor, reference, "resolved", "MESSAGE_RESOLVED", false)
}

fn transition(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    to_status: &str,
    event_type: &str,
    recipient_only: bool,
) -> Result<Message> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let message = get(&tx, reference)?;

    let allowed = if recipient_only {
        message.to_agent == actor.id
    } else {
        message.from_agent == actor.id || message.to_agent == actor.id
    };
    if !allowed {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!("{} 与 {} 无关，无法操作", message.code, actor.name),
        ));
    }
    if message.status == "closed" || (message.status == "resolved" && to_status == "resolved") {
        return Err(AppError::new(
            ErrorCode::MessageStateInvalid,
            format!("{} 当前状态 {} 不能改为 {to_status}", message.code, message.status),
        ));
    }

    let now = now_ts();
    if to_status == "acknowledged" {
        tx.execute(
            "UPDATE messages SET status = ?1, replied_at = COALESCE(replied_at, ?2) WHERE id = ?3",
            params![to_status, now, message.id],
        )?;
    } else {
        tx.execute(
            "UPDATE messages SET status = ?1 WHERE id = ?2",
            params![to_status, message.id],
        )?;
    }

    events::append(
        &tx,
        event_type,
        &actor.id,
        "message",
        &message.id,
        json!({"code": message.code, "to": to_status}),
    )?;

    let updated = get(&tx, &message.code)?;
    tx.commit()?;
    Ok(updated)
}