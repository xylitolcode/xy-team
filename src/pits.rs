//! 项目坑：所有 Agent 共享的踩坑记录。
//!
//! 谁踩了坑就记一条，别人不用再踩一遍。写入必须带身份（记在谁头上），
//! 但读取不需要——新来的 Agent 还没 join 也能先看坑。
//!
//! 单条有字数上限，防止有人把整篇调试日志倒进来：坑是路标，不是存档。

use crate::agents::Agent;
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

pub const STATUSES: &[&str] = &["open", "resolved"];

#[derive(Debug, Clone, Serialize)]
pub struct Pit {
    pub id: String,
    pub code: String,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub task_id: Option<String>,
    pub task_code: Option<String>,
    pub status: String,
    pub created_by: String,
    pub created_by_name: Option<String>,
    pub created_at: i64,
    pub resolved_by: Option<String>,
    pub resolved_by_name: Option<String>,
    pub resolved_at: Option<i64>,
}

impl Pit {
    /// 正文按字符数计量：中文一个字算一个，emoji 也算一个
    pub fn body_chars(&self) -> usize {
        self.body.chars().count()
    }
}

const COLS: &str = "p.id, p.code, p.title, p.body, p.tags, p.task_id,
                    (SELECT code FROM tasks WHERE tasks.id = p.task_id),
                    p.status, p.created_by,
                    (SELECT name FROM agents WHERE agents.id = p.created_by),
                    p.created_at, p.resolved_by,
                    (SELECT name FROM agents WHERE agents.id = p.resolved_by),
                    p.resolved_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Pit> {
    let tags: String = row.get(4)?;
    Ok(Pit {
        id: row.get(0)?,
        code: row.get(1)?,
        title: row.get(2)?,
        body: row.get(3)?,
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        task_id: row.get(5)?,
        task_code: row.get(6)?,
        status: row.get(7)?,
        created_by: row.get(8)?,
        created_by_name: row.get(9)?,
        created_at: row.get(10)?,
        resolved_by: row.get(11)?,
        resolved_by_name: row.get(12)?,
        resolved_at: row.get(13)?,
    })
}

pub fn get(conn: &Connection, reference: &str) -> Result<Pit> {
    let sql = format!("SELECT {COLS} FROM pits p WHERE p.code = ?1 OR p.id = ?1");
    conn.query_row(&sql, params![reference], from_row)
        .optional()?
        .ok_or_else(|| AppError::new(ErrorCode::PitNotFound, format!("坑 {reference} 不存在")))
}

pub fn list(conn: &Connection, status: Option<&str>, keyword: Option<&str>) -> Result<Vec<Pit>> {
    if let Some(value) = status {
        if !STATUSES.contains(&value) {
            return Err(AppError::new(
                ErrorCode::Usage,
                format!("坑的状态必须是 {} 之一", STATUSES.join(" / ")),
            ));
        }
    }

    let mut clauses: Vec<&str> = Vec::new();
    if status.is_some() {
        clauses.push("p.status = :status");
    }
    if keyword.is_some() {
        clauses.push("(p.title LIKE :kw OR p.body LIKE :kw)");
    }
    let mut sql = format!("SELECT {COLS} FROM pits p");
    if !clauses.is_empty() {
        sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
    }
    sql.push_str(" ORDER BY p.code DESC");

    let mut stmt = conn.prepare(&sql)?;
    let mut named: Vec<(&str, String)> = Vec::new();
    if let Some(value) = status {
        named.push((":status", value.to_string()));
    }
    if let Some(value) = keyword {
        named.push((":kw", format!("%{}%", value.trim())));
    }
    let bound: Vec<(&str, &dyn rusqlite::ToSql)> =
        named.iter().map(|(k, v)| (*k, v as &dyn rusqlite::ToSql)).collect();
    let rows = stmt.query_map(bound.as_slice(), from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn next_code(conn: &Connection) -> Result<String> {
    conn.execute("UPDATE counters SET value = value + 1 WHERE name = 'pit'", [])?;
    let value: i64 = conn.query_row("SELECT value FROM counters WHERE name = 'pit'", [], |r| r.get(0))?;
    Ok(format!("PIT-{value:03}"))
}

/// 字数上限在这里卡死：超了直接拒绝，并告诉对方砍多少
fn check_len(label: &str, text: &str, limit: usize) -> Result<()> {
    let count = text.chars().count();
    if count > limit {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{label}超长：{count} 字，上限 {limit} 字，请砍掉 {} 字", count - limit),
        )
        .with_details(json!({"field": label, "chars": count, "limit": limit})));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn add(
    conn: &mut Connection,
    actor: &Agent,
    title: &str,
    body: &str,
    tags: &[String],
    task_ref: Option<&str>,
    limits: &crate::config::Limits,
) -> Result<Pit> {
    let title = title.trim();
    let body = body.trim();
    if title.is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "坑的标题不能为空"));
    }
    if body.is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "坑的正文不能为空：写清现象和绕法"));
    }
    check_len("标题", title, limits.pit_title_chars)?;
    check_len("正文", body, limits.pit_max_chars)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task_id = match task_ref {
        Some(reference) => Some(crate::tasks::get(&tx, reference)?.id),
        None => None,
    };

    let code = next_code(&tx)?;
    let id = uuid::Uuid::new_v4().to_string();
    let tags_json = serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string());

    tx.execute(
        "INSERT INTO pits (id, code, title, body, tags, task_id, status, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7, ?8)",
        params![id, code, title, body, tags_json, task_id, actor.id, now_ts()],
    )?;

    let event_id = events::append(
        &tx,
        "PIT_RECORDED",
        &actor.id,
        "pit",
        &id,
        json!({"code": code, "title": title, "task": task_ref}),
    )?;
    // 坑是公共资产：除了自己，所有人都该收到
    let recipients = all_agent_ids(&tx, Some(&actor.id))?;
    events::notify(&tx, event_id, &recipients)?;

    let pit = get(&tx, &code)?;
    tx.commit()?;
    Ok(pit)
}

/// 填坑。谁填的记在谁头上；已经填过的再填一次是幂等空操作
pub fn resolve(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Pit> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pit = get(&tx, reference)?;
    if pit.status == "resolved" {
        tx.commit()?;
        return Ok(pit);
    }

    let now = now_ts();
    tx.execute(
        "UPDATE pits SET status = 'resolved', resolved_by = ?1, resolved_at = ?2 WHERE id = ?3",
        params![actor.id, now, pit.id],
    )?;
    let event_id = events::append(
        &tx,
        "PIT_RESOLVED",
        &actor.id,
        "pit",
        &pit.id,
        json!({"code": pit.code, "title": pit.title}),
    )?;
    let mut recipients = vec![pit.created_by.clone()];
    recipients.retain(|r| r != &actor.id);
    events::notify(&tx, event_id, &recipients)?;

    let updated = get(&tx, &pit.id)?;
    tx.commit()?;
    Ok(updated)
}

/// 坑又冒出来了：重新打开，改记新作者
pub fn reopen(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Pit> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pit = get(&tx, reference)?;
    if pit.status == "open" {
        tx.commit()?;
        return Ok(pit);
    }
    tx.execute(
        "UPDATE pits SET status = 'open', resolved_by = NULL, resolved_at = NULL WHERE id = ?1",
        params![pit.id],
    )?;
    events::append(
        &tx,
        "PIT_REOPENED",
        &actor.id,
        "pit",
        &pit.id,
        json!({"code": pit.code, "title": pit.title}),
    )?;
    let updated = get(&tx, &pit.id)?;
    tx.commit()?;
    Ok(updated)
}

fn all_agent_ids(conn: &Connection, except: Option<&str>) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT id FROM agents WHERE id <> ?1")?;
    let rows = stmt.query_map(params![except.unwrap_or("")], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}