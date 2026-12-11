//! 里程碑：一组任务的边界。
//!
//! 动机很朴素——Agent 拆任务会拆上瘾。给它一个里程碑，它就有了"这批就到这儿"的
//! 停止条件：锁定之后，这个范围里不再收新卡，也不收新子任务，要继续就得再开一个
//! 里程碑（留痕、可见、可追责）。

use crate::agents::Agent;
use crate::auth::can_review;
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

pub const STATUSES: &[&str] = &["open", "locked"];

#[derive(Debug, Clone, Serialize)]
pub struct Milestone {
    pub id: String,
    pub code: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub due_at: Option<i64>,
    pub created_by: String,
    pub created_by_name: Option<String>,
    pub created_at: i64,
    pub locked_at: Option<i64>,
    pub locked_by: Option<String>,
    pub locked_by_name: Option<String>,
    /// 这个里程碑下的任务数与完成数
    pub task_total: i64,
    pub task_done: i64,
}

impl Milestone {
    pub fn is_locked(&self) -> bool {
        self.status == "locked"
    }
}

const COLS: &str = "m.id, m.code, m.title, m.description, m.status, m.due_at, m.created_by,
                    (SELECT name FROM agents WHERE agents.id = m.created_by),
                    m.created_at, m.locked_at, m.locked_by,
                    (SELECT name FROM agents WHERE agents.id = m.locked_by),
                    (SELECT COUNT(*) FROM tasks t WHERE t.milestone_id = m.id),
                    (SELECT COUNT(*) FROM tasks t WHERE t.milestone_id = m.id AND t.status = 'completed')";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Milestone> {
    Ok(Milestone {
        id: row.get(0)?,
        code: row.get(1)?,
        title: row.get(2)?,
        description: row.get(3)?,
        status: row.get(4)?,
        due_at: row.get(5)?,
        created_by: row.get(6)?,
        created_by_name: row.get(7)?,
        created_at: row.get(8)?,
        locked_at: row.get(9)?,
        locked_by: row.get(10)?,
        locked_by_name: row.get(11)?,
        task_total: row.get(12)?,
        task_done: row.get(13)?,
    })
}

/// 按 code（MS-001）或 UUID 取里程碑
pub fn get(conn: &Connection, reference: &str) -> Result<Milestone> {
    let sql = format!("SELECT {COLS} FROM milestones m WHERE m.code = ?1 OR m.id = ?1");
    conn.query_row(&sql, params![reference], from_row)
        .optional()?
        .ok_or_else(|| {
            AppError::new(ErrorCode::MilestoneNotFound, format!("里程碑 {reference} 不存在"))
        })
}

pub fn list(conn: &Connection, status: Option<&str>) -> Result<Vec<Milestone>> {
    if let Some(value) = status {
        if !STATUSES.contains(&value) {
            return Err(AppError::new(
                ErrorCode::Usage,
                format!("里程碑状态必须是 {} 之一", STATUSES.join(" / ")),
            ));
        }
    }
    let mut sql = format!("SELECT {COLS} FROM milestones m WHERE 1 = 1");
    if status.is_some() {
        sql.push_str(" AND m.status = :status");
    }
    sql.push_str(" ORDER BY m.code DESC");
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    if let Some(value) = status {
        let bound: Vec<(&str, &dyn rusqlite::ToSql)> = vec![(":status", &value as &dyn rusqlite::ToSql)];
        let rows = stmt.query_map(bound.as_slice(), from_row)?;
        for row in rows {
            out.push(row?);
        }
    } else {
        let rows = stmt.query_map([], from_row)?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

fn next_code(conn: &Connection) -> Result<String> {
    conn.execute("UPDATE counters SET value = value + 1 WHERE name = 'milestone'", [])?;
    let value: i64 =
        conn.query_row("SELECT value FROM counters WHERE name = 'milestone'", [], |r| r.get(0))?;
    Ok(format!("MS-{value:03}"))
}

pub fn create(
    conn: &mut Connection,
    actor: &Agent,
    title: &str,
    description: &str,
    due_at: Option<i64>,
) -> Result<Milestone> {
    if title.trim().is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "里程碑标题不能为空"));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let code = next_code(&tx)?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ts();

    tx.execute(
        "INSERT INTO milestones (id, code, title, description, status, due_at, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?7)",
        params![id, code, title.trim(), description, due_at, actor.id, now],
    )?;

    let event_id = events::append(
        &tx,
        "MILESTONE_CREATED",
        &actor.id,
        "milestone",
        &id,
        json!({"code": code, "title": title, "due_at": due_at}),
    )?;
    // 里程碑是全员可见的边界，所有 Agent 都该知道有这么个东西
    let recipients = all_agent_ids(&tx, None)?;
    events::notify(&tx, event_id, &recipients)?;

    let milestone = get(&tx, &code)?;
    tx.commit()?;
    Ok(milestone)
}

/// 锁定 / 解锁。锁是给人用的刹车，权限跟审核一致（创建者 / human / reviewer / lead）
pub fn set_locked(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    locked: bool,
    reason: Option<&str>,
) -> Result<Milestone> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let milestone = get(&tx, reference)?;

    if !can_review(actor, &milestone.created_by) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有里程碑创建者或 human / reviewer / lead 可以锁定或解锁",
        ));
    }
    if milestone.is_locked() == locked {
        return Ok(milestone);
    }

    let now = now_ts();
    if locked {
        tx.execute(
            "UPDATE milestones SET status = 'locked', locked_at = ?1, locked_by = ?2 WHERE id = ?3",
            params![now, actor.id, milestone.id],
        )?;
    } else {
        tx.execute(
            "UPDATE milestones SET status = 'open', locked_at = NULL, locked_by = NULL WHERE id = ?1",
            params![milestone.id],
        )?;
    }

    let event_id = events::append(
        &tx,
        if locked { "MILESTONE_LOCKED" } else { "MILESTONE_UNLOCKED" },
        &actor.id,
        "milestone",
        &milestone.id,
        json!({"code": milestone.code, "status": if locked {"locked"} else {"open"}, "reason": reason}),
    )?;
    let recipients = all_agent_ids(&tx, Some(&actor.id))?;
    events::notify(&tx, event_id, &recipients)?;

    let updated = get(&tx, &milestone.id)?;
    tx.commit()?;
    Ok(updated)
}

/// 新建任务 / 子任务前的边界检查：锁了就不许再加
pub fn ensure_open_for_new_task(
    _conn: &Connection,
    milestone: Option<&Milestone>,
    parent_code: Option<&str>,
) -> Result<()> {
    let Some(milestone) = milestone else {
        return Ok(());
    };
    if !milestone.is_locked() {
        return Ok(());
    }
    let where_ = match parent_code {
        Some(code) => format!("{}（{code} 的子任务）", milestone.code),
        None => milestone.code.clone(),
    };
    Err(AppError::new(
        ErrorCode::MilestoneLocked,
        format!(
            "{where_} 已锁定，不再接受新任务或子任务。\
             确实还要拆，就另开一个里程碑（team milestone create），或者请 human 解锁（team milestone unlock {}）",
            milestone.code
        ),
    )
    .with_details(json!({"milestone": milestone.code, "parent": parent_code})))
}

/// 取一批 Agent id，可选排除某人（一般排除操作者自己）
fn all_agent_ids(conn: &Connection, except: Option<&str>) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT id FROM agents WHERE id <> ?1")?;
    let rows = stmt.query_map(params![except.unwrap_or("")], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}