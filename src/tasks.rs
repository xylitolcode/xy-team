use crate::agents::{self, Agent};
use crate::auth::can_review;
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

pub const PRIORITIES: &[&str] = &["low", "normal", "high", "urgent"];

#[derive(Debug, Clone, Serialize)]
pub struct Task {
    pub id: String,
    pub code: String,
    pub parent_id: Option<String>,
    pub title: String,
    pub description: String,
    pub role: Option<String>,
    pub assignee: Option<String>,
    pub assignee_name: Option<String>,
    pub priority: String,
    pub status: String,
    pub acceptance_criteria: Vec<String>,
    pub block_reason: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub submitted_at: Option<i64>,
    pub completed_at: Option<i64>,
}

const COLS: &str = "t.id, t.code, t.parent_id, t.title, t.description, t.role, t.assignee,
                    t.priority, t.status, t.acceptance_criteria, t.block_reason, t.created_by,
                    t.created_at, t.updated_at, t.submitted_at, t.completed_at,
                    (SELECT name FROM agents WHERE agents.id = t.assignee) AS assignee_name";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let criteria: String = row.get(9)?;
    Ok(Task {
        id: row.get(0)?,
        code: row.get(1)?,
        parent_id: row.get(2)?,
        title: row.get(3)?,
        description: row.get(4)?,
        role: row.get(5)?,
        assignee: row.get(6)?,
        assignee_name: row.get(16)?,
        priority: row.get(7)?,
        status: row.get(8)?,
        acceptance_criteria: serde_json::from_str(&criteria).unwrap_or_default(),
        block_reason: row.get(10)?,
        created_by: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        submitted_at: row.get(14)?,
        completed_at: row.get(15)?,
    })
}

/// 按 code（TASK-001）或 UUID 取任务
pub fn get(conn: &Connection, reference: &str) -> Result<Task> {
    let sql = format!("SELECT {COLS} FROM tasks t WHERE t.code = ?1 OR t.id = ?1");
    conn.query_row(&sql, params![reference], from_row)
        .optional()?
        .ok_or_else(|| {
            AppError::new(ErrorCode::TaskNotFound, format!("任务 {reference} 不存在"))
        })
}

pub fn list(
    conn: &Connection,
    status: Option<&str>,
    assignee_name: Option<&str>,
    role: Option<&str>,
) -> Result<Vec<Task>> {
    let mut sql = format!(
        "SELECT {COLS} FROM tasks t WHERE 1 = 1"
    );
    if status.is_some() {
        sql.push_str(" AND t.status = :status");
    }
    if assignee_name.is_some() {
        sql.push_str(" AND t.assignee = (SELECT id FROM agents WHERE name = :assignee)");
    }
    if role.is_some() {
        sql.push_str(" AND t.role = :role");
    }
    sql.push_str(
        " ORDER BY CASE t.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 ELSE 3 END, t.created_at",
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut named: Vec<(&str, String)> = Vec::new();
    if let Some(s) = status {
        named.push((":status", s.to_string()));
    }
    if let Some(a) = assignee_name {
        named.push((":assignee", a.to_string()));
    }
    if let Some(r) = role {
        named.push((":role", r.to_string()));
    }
    let bound: Vec<(&str, &dyn rusqlite::ToSql)> = named
        .iter()
        .map(|(key, value)| (*key, value as &dyn rusqlite::ToSql))
        .collect();
    let rows = stmt.query_map(bound.as_slice(), from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 当前 Agent 可以认领的任务
pub fn available_for(conn: &Connection, actor: &Agent) -> Result<Vec<Task>> {
    let sql = format!(
        "SELECT {COLS} FROM tasks t
         WHERE t.status = 'available' AND (t.role IS NULL OR t.role = ?1)
         ORDER BY CASE t.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 ELSE 3 END, t.created_at"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![actor.role], from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn next_code(conn: &Connection, counter: &str, prefix: &str) -> Result<String> {
    conn.execute("UPDATE counters SET value = value + 1 WHERE name = ?1", params![counter])?;
    let value: i64 = conn.query_row(
        "SELECT value FROM counters WHERE name = ?1",
        params![counter],
        |r| r.get(0),
    )?;
    Ok(format!("{prefix}-{value:03}"))
}

fn validate_priority(priority: &str) -> Result<()> {
    if PRIORITIES.contains(&priority) {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorCode::Usage,
            format!("优先级必须是 {} 之一，收到 {priority}", PRIORITIES.join(" / ")),
        ))
    }
}

pub fn create(
    conn: &mut Connection,
    actor: &Agent,
    title: &str,
    role: Option<&str>,
    priority: &str,
    description: &str,
    acceptance: &[String],
) -> Result<Task> {
    if title.trim().is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "任务标题不能为空"));
    }
    validate_priority(priority)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let code = next_code(&tx, "task", "TASK")?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ts();
    let criteria = serde_json::to_string(acceptance).unwrap_or_else(|_| "[]".to_string());

    tx.execute(
        "INSERT INTO tasks (id, code, title, description, role, priority, status,
                            acceptance_criteria, created_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'available', ?7, ?8, ?9, ?9)",
        params![id, code, title.trim(), description, role, priority, criteria, actor.id, now],
    )?;

    let event_id = events::append(
        &tx,
        "TASK_CREATED",
        &actor.id,
        "task",
        &id,
        json!({"code": code, "title": title, "role": role, "priority": priority}),
    )?;

    let mut recipients = Vec::new();
    if let Some(role) = role {
        let mut stmt = tx.prepare("SELECT id FROM agents WHERE role = ?1 AND id <> ?2")?;
        let ids = stmt.query_map(params![role, actor.id], |r| r.get::<_, String>(0))?;
        for id in ids {
            recipients.push(id?);
        }
    }
    events::notify(&tx, event_id, &recipients)?;

    let task = get(&tx, &code)?;
    tx.commit()?;
    Ok(task)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Claim,
    Start,
    Block,
    Submit,
    Review,
    Reject,
    Complete,
    Cancel,
    Release,
}

impl Op {
    pub fn allowed_from(self) -> &'static [&'static str] {
        match self {
            Op::Claim => &["available"],
            Op::Start => &["claimed", "blocked"],
            Op::Block => &["in_progress"],
            Op::Submit => &["in_progress"],
            Op::Review => &["submitted"],
            Op::Reject => &["reviewing"],
            Op::Complete => &["submitted", "reviewing"],
            Op::Cancel => &["available", "claimed", "in_progress", "blocked", "submitted", "reviewing"],
            Op::Release => &["claimed"],
        }
    }

    fn target(self) -> &'static str {
        match self {
            Op::Claim => "claimed",
            Op::Start => "in_progress",
            Op::Block => "blocked",
            Op::Submit => "submitted",
            Op::Review => "reviewing",
            Op::Reject => "in_progress",
            Op::Complete => "completed",
            Op::Cancel => "cancelled",
            Op::Release => "available",
        }
    }

    fn event_type(self) -> &'static str {
        match self {
            Op::Claim => "TASK_CLAIMED",
            Op::Start => "TASK_STARTED",
            Op::Block => "TASK_BLOCKED",
            Op::Submit => "TASK_SUBMITTED",
            Op::Review => "TASK_REVIEW_STARTED",
            Op::Reject => "TASK_REJECTED",
            Op::Complete => "TASK_COMPLETED",
            Op::Cancel => "TASK_CANCELLED",
            Op::Release => "TASK_RELEASED",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Op::Claim => "claim",
            Op::Start => "start",
            Op::Block => "block",
            Op::Submit => "submit",
            Op::Review => "review",
            Op::Reject => "reject",
            Op::Complete => "complete",
            Op::Cancel => "cancel",
            Op::Release => "release",
        }
    }

    /// 需要 reason 的动作
    pub fn requires_reason(self) -> bool {
        matches!(self, Op::Block | Op::Reject)
    }
}

fn ensure_permission(actor: &Agent, task: &Task, op: Op) -> Result<()> {
    match op {
        Op::Claim => match (&task.role, &actor.role) {
            (Some(required), Some(mine)) if required == mine => Ok(()),
            (Some(required), _) => Err(AppError::new(
                ErrorCode::PermissionDenied,
                format!("{} 需要 {} 角色认领，当前身份角色为 {:?}", task.code, required, actor.role),
            )
            .with_details(json!({"required_role": required}))),
            (None, _) => Ok(()),
        },
        Op::Start | Op::Block | Op::Submit => {
            if task.assignee.as_deref() == Some(actor.id.as_str()) {
                Ok(())
            } else {
                Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    format!("{} 不是由 {} 负责", task.code, actor.name),
                ))
            }
        }
        Op::Review | Op::Reject | Op::Complete | Op::Cancel => {
            if can_review(actor, &task.created_by) {
                Ok(())
            } else {
                Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    "只有任务创建者或 reviewer / human / lead 角色可以审核",
                ))
            }
        }
        Op::Release => {
            if task.assignee.as_deref() == Some(actor.id.as_str()) || can_review(actor, &task.created_by)
            {
                Ok(())
            } else {
                Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    format!("{} 不是由 {} 负责，且无权释放", task.code, actor.name),
                ))
            }
        }
    }
}

/// 在单个 IMMEDIATE 事务内完成：校验状态 → 条件更新 → 写事件 → 生成通知
pub fn apply(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    op: Op,
    reason: Option<&str>,
) -> Result<Task> {
    if op.requires_reason() && reason.map(str::trim).unwrap_or("").is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{} 需要 --reason 说明原因", op.label()),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;
    ensure_permission(actor, &task, op)?;

    let from = task.status.clone();
    if !op.allowed_from().contains(&from.as_str()) {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("任务 {} 当前状态为 {from}，不能执行 {}", task.code, op.label()),
        )
        .with_details(json!({"status": from, "allowed_from": op.allowed_from()})));
    }

    let now = now_ts();
    let changed = match op {
        Op::Claim => tx.execute(
            "UPDATE tasks SET status='claimed', assignee=?1, updated_at=?2
             WHERE id=?3 AND status='available'",
            params![actor.id, now, task.id],
        )?,
        Op::Start => tx.execute(
            "UPDATE tasks SET status='in_progress', updated_at=?1 WHERE id=?2 AND status=?3",
            params![now, task.id, from],
        )?,
        Op::Block => tx.execute(
            "UPDATE tasks SET status='blocked', block_reason=?1, updated_at=?2
             WHERE id=?3 AND status=?4",
            params![reason, now, task.id, from],
        )?,
        Op::Submit => tx.execute(
            "UPDATE tasks SET status='submitted', submitted_at=?1, updated_at=?1
             WHERE id=?2 AND status=?3",
            params![now, task.id, from],
        )?,
        Op::Review => tx.execute(
            "UPDATE tasks SET status='reviewing', updated_at=?1 WHERE id=?2 AND status=?3",
            params![now, task.id, from],
        )?,
        Op::Reject => tx.execute(
            "UPDATE tasks SET status='in_progress', block_reason=?1, submitted_at=NULL, updated_at=?2
             WHERE id=?3 AND status=?4",
            params![reason, now, task.id, from],
        )?,
        Op::Complete => tx.execute(
            "UPDATE tasks SET status='completed', completed_at=?1, updated_at=?1
             WHERE id=?2 AND status=?3",
            params![now, task.id, from],
        )?,
        Op::Cancel => tx.execute(
            "UPDATE tasks SET status='cancelled', updated_at=?1 WHERE id=?2 AND status=?3",
            params![now, task.id, from],
        )?,
        Op::Release => tx.execute(
            "UPDATE tasks SET status='available', assignee=NULL, updated_at=?1
             WHERE id=?2 AND status=?3",
            params![now, task.id, from],
        )?,
    };

    if changed != 1 {
        // 并发下的败者：状态已被别人改掉
        return Err(AppError::new(
            ErrorCode::TaskAlreadyClaimed,
            format!("任务 {} 已被其他 Agent 抢先处理", task.code),
        ));
    }

    let event_id = events::append(
        &tx,
        op.event_type(),
        &actor.id,
        "task",
        &task.id,
        json!({
            "code": task.code,
            "from": from,
            "to": op.target(),
            "reason": reason,
        }),
    )?;

    let mut recipients = Vec::new();
    if let Some(assignee) = &task.assignee {
        recipients.push(assignee.clone());
    }
    if op == Op::Claim {
        recipients.push(actor.id.clone());
    }
    recipients.push(task.created_by.clone());
    recipients.retain(|r| r != &actor.id);
    events::notify(&tx, event_id, &recipients)?;

    // Agent 自身状态跟着动作走，供 team agents 展示
    let actor_status = match op {
        Op::Claim | Op::Start => "working",
        Op::Block => "blocked",
        _ => "idle",
    };
    crate::agents::set_status(&tx, &actor.id, actor_status)?;

    let updated = get(&tx, &task.code)?;
    tx.commit()?;
    Ok(updated)
}

/// 人类指派：把任务直接落到某个 Agent 头上。可用状态与已认领状态都能改派。
pub fn assign(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    to_name: &str,
) -> Result<Task> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    if !can_review(actor, &task.created_by) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有任务创建者或 human / reviewer / lead 可以指派任务",
        ));
    }
    if !matches!(task.status.as_str(), "available" | "claimed") {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("任务 {} 当前状态为 {}，只有 available / claimed 可以指派", task.code, task.status),
        ));
    }

    let target = agents::find_by_name(&tx, to_name)?.ok_or_else(|| {
        AppError::new(ErrorCode::AgentNotFound, format!("Agent {to_name} 不存在"))
    })?;

    if let (Some(required), mine) = (&task.role, target.role.as_deref()) {
        if Some(required.as_str()) != mine {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "{} 需要 {} 角色，{} 当前角色是 {}",
                    task.code,
                    required,
                    target.name,
                    mine.unwrap_or("无")
                ),
            )
            .with_details(json!({"required_role": required, "target_role": mine})));
        }
    }

    let previous = task.assignee.clone();
    let now = now_ts();
    let changed = tx.execute(
        "UPDATE tasks SET status='claimed', assignee=?1, updated_at=?2
         WHERE id=?3 AND status IN ('available', 'claimed')",
        params![target.id, now, task.id],
    )?;
    if changed != 1 {
        return Err(AppError::new(
            ErrorCode::TaskAlreadyClaimed,
            format!("任务 {} 的状态刚被别人改掉，指派失败", task.code),
        ));
    }

    let event_id = events::append(
        &tx,
        "TASK_ASSIGNED",
        &actor.id,
        "task",
        &task.id,
        json!({
            "code": task.code,
            "from": task.status,
            "to": "claimed",
            "assignee": target.name,
            "previous_assignee": previous,
        }),
    )?;

    let mut recipients = vec![target.id.clone(), task.created_by.clone()];
    if let Some(old) = previous {
        recipients.push(old);
    }
    recipients.retain(|r| r != &actor.id);
    events::notify(&tx, event_id, &recipients)?;

    let updated = get(&tx, &task.code)?;
    tx.commit()?;
    Ok(updated)
}