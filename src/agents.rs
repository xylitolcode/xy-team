use crate::error::{AppError, ErrorCode, Result};
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub last_seen_at: i64,
}

const SELECT_COLS: &str = "id, name, role, status, created_at, last_seen_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    Ok(Agent {
        id: row.get(0)?,
        name: row.get(1)?,
        role: row.get(2)?,
        status: row.get(3)?,
        created_at: row.get(4)?,
        last_seen_at: row.get(5)?,
    })
}

pub fn find_by_name(conn: &Connection, name: &str) -> Result<Option<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents WHERE name = ?1");
    Ok(conn.query_row(&sql, params![name], from_row).optional()?)
}

pub fn find_by_id(conn: &Connection, id: &str) -> Result<Option<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents WHERE id = ?1");
    Ok(conn.query_row(&sql, params![id], from_row).optional()?)
}

/// 按 token 哈希反查身份，`TEAM_TOKEN` 模式用
pub fn find_by_token(conn: &Connection, token_hash: &str) -> Result<Option<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents WHERE token_hash = ?1");
    Ok(conn.query_row(&sql, params![token_hash], from_row).optional()?)
}

pub fn list(conn: &Connection) -> Result<Vec<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents ORDER BY created_at, name");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn create(
    conn: &Connection,
    name: &str,
    role: Option<&str>,
    capabilities: &[String],
    token_hash: &str,
) -> Result<Agent> {
    let now = now_ts();
    let id = uuid::Uuid::new_v4().to_string();
    let caps = serde_json::to_string(capabilities).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        "INSERT INTO agents (id, name, role, capabilities, status, token_hash, last_seen_at, created_at)
         VALUES (?1, ?2, ?3, ?4, 'idle', ?5, ?6, ?6)",
        params![id, name, role, caps, token_hash, now],
    )?;
    find_by_id(conn, &id)?.ok_or_else(|| AppError::new(ErrorCode::Internal, "Agent 写入后读取失败"))
}

pub fn set_token_hash(conn: &Connection, agent_id: &str, token_hash: &str) -> Result<()> {
    conn.execute(
        "UPDATE agents SET token_hash = ?1 WHERE id = ?2",
        params![token_hash, agent_id],
    )?;
    Ok(())
}

pub fn set_role(conn: &Connection, agent_id: &str, role: &str) -> Result<()> {
    conn.execute("UPDATE agents SET role = ?1 WHERE id = ?2", params![role, agent_id])?;
    Ok(())
}

/// 状态真变了才落库并写事件；同值重复设置不留噪音事件
pub fn set_status(conn: &Connection, agent_id: &str, status: &str) -> Result<()> {
    let current: Option<String> = conn
        .query_row("SELECT status FROM agents WHERE id = ?1", params![agent_id], |row| row.get(0))
        .optional()?;
    if current.as_deref() == Some(status) {
        return Ok(());
    }
    conn.execute("UPDATE agents SET status = ?1 WHERE id = ?2", params![status, agent_id])?;
    crate::events::append(
        conn,
        "AGENT_STATUS_CHANGED",
        agent_id,
        "agent",
        agent_id,
        serde_json::json!({ "from": current, "to": status }),
    )?;
    Ok(())
}

/// 每次命令执行刷新活跃时间；offline 由查询侧按阈值推导，不写库
pub fn touch(conn: &Connection, agent_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE agents SET last_seen_at = ?1 WHERE id = ?2",
        params![now_ts(), agent_id],
    )?;
    Ok(())
}