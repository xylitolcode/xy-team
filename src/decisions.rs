use crate::agents::Agent;
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

pub const STATUSES: &[&str] = &["proposed", "accepted", "rejected", "superseded"];

#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    pub id: String,
    pub code: Option<String>,
    pub title: String,
    pub content: String,
    pub status: String,
    pub version: i64,
    pub supersedes: Option<String>,
    pub scope: String,
    pub created_by: String,
    pub created_by_name: Option<String>,
    pub created_at: i64,
}

const COLS: &str = "d.id, d.code, d.title, d.content, d.status, d.version, d.supersedes, d.scope,
                    d.created_by,
                    (SELECT name FROM agents WHERE agents.id = d.created_by) AS created_by_name,
                    d.created_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Decision> {
    Ok(Decision {
        id: row.get(0)?,
        code: row.get(1)?,
        title: row.get(2)?,
        content: row.get(3)?,
        status: row.get(4)?,
        version: row.get(5)?,
        supersedes: row.get(6)?,
        scope: row.get(7)?,
        created_by: row.get(8)?,
        created_by_name: row.get(9)?,
        created_at: row.get(10)?,
    })
}

pub fn get(conn: &Connection, reference: &str) -> Result<Decision> {
    let sql = format!("SELECT {COLS} FROM decisions d WHERE d.code = ?1 OR d.id = ?1");
    conn.query_row(&sql, params![reference], from_row)
        .optional()?
        .ok_or_else(|| {
            AppError::new(ErrorCode::DecisionNotFound, format!("决策 {reference} 不存在"))
        })
}

pub fn list(conn: &Connection, status: Option<&str>, scope: Option<&str>) -> Result<Vec<Decision>> {
    if let Some(s) = status {
        if !STATUSES.contains(&s) {
            return Err(AppError::new(
                ErrorCode::Usage,
                format!("决策状态必须是 {} 之一", STATUSES.join(" / ")),
            ));
        }
    }
    let mut sql = format!("SELECT {COLS} FROM decisions d WHERE 1 = 1");
    if status.is_some() {
        sql.push_str(" AND d.status = :status");
    }
    if scope.is_some() {
        sql.push_str(" AND d.scope = :scope");
    }
    sql.push_str(" ORDER BY d.code DESC");

    let mut stmt = conn.prepare(&sql)?;
    let mut named: Vec<(&str, String)> = Vec::new();
    if let Some(s) = status {
        named.push((":status", s.to_string()));
    }
    if let Some(s) = scope {
        named.push((":scope", s.to_string()));
    }
    let bound: Vec<(&str, &dyn rusqlite::ToSql)> = named
        .iter()
        .map(|(k, v)| (*k, v as &dyn rusqlite::ToSql))
        .collect();
    let rows = stmt.query_map(bound.as_slice(), from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn next_code(conn: &Connection) -> Result<String> {
    conn.execute("UPDATE counters SET value = value + 1 WHERE name = 'decision'", [])?;
    let value: i64 =
        conn.query_row("SELECT value FROM counters WHERE name = 'decision'", [], |r| r.get(0))?;
    Ok(format!("DEC-{value:03}"))
}

/// accepted 是新版本推翻旧版本；旧版本进 superseded，不进回收站
pub fn propose(
    conn: &mut Connection,
    actor: &Agent,
    title: &str,
    scope: &str,
    body: &str,
    supersedes: Option<&str>,
) -> Result<Decision> {
    if title.trim().is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "决策标题不能为空"));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let (supersedes_id, version) = match supersedes {
        Some(reference) => {
            let old = get(&tx, reference)?;
            if old.status == "superseded" {
                return Err(AppError::new(
                    ErrorCode::Usage,
                    format!("{} 已经被更新的决策取代了", old.code.unwrap_or_default()),
                ));
            }
            (Some(old.id), old.version + 1)
        }
        None => (None, 1),
    };

    let code = next_code(&tx)?;
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO decisions (id, code, title, content, status, version, supersedes, scope, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, 'proposed', ?5, ?6, ?7, ?8, ?9)",
        params![id, code, title.trim(), body, version, supersedes_id, scope, actor.id, now_ts()],
    )?;

    let event_id = events::append(
        &tx,
        "DECISION_CREATED",
        &actor.id,
        "decision",
        &id,
        json!({"code": code, "title": title, "scope": scope}),
    )?;
    let mut recipients = Vec::new();
    {
        let mut stmt = tx.prepare("SELECT id FROM agents WHERE role IN ('human', 'reviewer', 'lead')")?;
        let ids = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for rid in ids {
            recipients.push(rid?);
        }
    }
    events::notify(&tx, event_id, &recipients)?;

    let decision = get(&tx, &code)?;
    tx.commit()?;
    Ok(decision)
}

/// 只有 human / reviewer / lead 能把决策定案，Agent 只能提
pub fn accept(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Decision> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let decision = get(&tx, reference)?;

    if !matches!(actor.role.as_deref(), Some("human") | Some("reviewer") | Some("lead")) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有 human / reviewer / lead 可以接受决策",
        ));
    }
    if decision.status == "accepted" {
        return Err(AppError::new(
            ErrorCode::DecisionStateInvalid,
            format!("{} 已经是 accepted 了", decision.code.unwrap_or_default()),
        ));
    }

    let now = now_ts();
    tx.execute(
        "UPDATE decisions SET status = 'accepted' WHERE id = ?1",
        params![decision.id],
    )?;
    let _ = now;

    if let Some(old_id) = &decision.supersedes {
        tx.execute(
            "UPDATE decisions SET status = 'superseded' WHERE id = ?1",
            params![old_id],
        )?;
        let old = get(&tx, old_id)?;
        events::append(
            &tx,
            "DECISION_UPDATED",
            &actor.id,
            "decision",
            old_id,
            json!({"code": old.code, "status": "superseded", "by": decision.code}),
        )?;
    }

    let event_id = events::append(
        &tx,
        "DECISION_UPDATED",
        &actor.id,
        "decision",
        &decision.id,
        json!({"code": decision.code, "status": "accepted"}),
    )?;
    events::notify(&tx, event_id, std::slice::from_ref(&decision.created_by))?;

    let updated = get(&tx, &decision.id)?;
    tx.commit()?;
    let _ = now;
    Ok(updated)
}

pub fn reject(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Decision> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let decision = get(&tx, reference)?;
    if !matches!(actor.role.as_deref(), Some("human") | Some("reviewer") | Some("lead")) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有 human / reviewer / lead 可以否决决策",
        ));
    }
    tx.execute(
        "UPDATE decisions SET status = 'rejected' WHERE id = ?1",
        params![decision.id],
    )?;
    events::append(
        &tx,
        "DECISION_UPDATED",
        &actor.id,
        "decision",
        &decision.id,
        json!({"code": decision.code, "status": "rejected"}),
    )?;
    let updated = get(&tx, &decision.id)?;
    tx.commit()?;
    Ok(updated)
}

pub fn to_markdown(items: &[Decision]) -> String {
    let mut out = String::from("# 决策记录\n\n");
    for d in items {
        out.push_str(&format!(
            "## {} · {} ({})\n\n- 状态: {} · 版本: v{} · 范围: {}\n- 提出: {}\n",
            d.code.clone().unwrap_or_default(),
            d.title,
            d.status,
            d.status,
            d.version,
            d.scope,
            d.created_by_name.clone().unwrap_or_else(|| d.created_by.clone())
        ));
        if !d.content.trim().is_empty() {
            out.push_str(&format!("\n{}\n", d.content.trim()));
        }
        out.push('\n');
    }
    if items.is_empty() {
        out.push_str("（还没有决策）\n");
    }
    out
}