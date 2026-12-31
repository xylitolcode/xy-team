use crate::agents::{self, Agent};
use crate::auth::can_review;
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const PRIORITIES: &[&str] = &["low", "normal", "high", "urgent"];

/// 审核方式：
/// - `cross`：默认，提交后得别人（创建者 / reviewer / human / lead）验收
/// - `self`：独立任务，谁干的谁自己验收，不再麻烦人类当传话筒
/// - `auto`：提交即完成，流水线活或改动极小的活用它
pub const REVIEW_MODES: &[&str] = &["cross", "self", "auto"];

/// 领取租约的默认时长（分钟）。项目可用 `projects.claim_ttl_minutes` 覆盖。
///
/// 为什么要有租约：有人领了卡就掉线、换了项目，卡还挂在他名下，别人不敢动。
/// 这类「持有并等待」光看依赖环是看不出来的——环里每个人都在动，
/// 而僵尸持有者是完全不动的那一个。
pub const DEFAULT_CLAIM_TTL_MINUTES: i64 = 20;

pub fn lease_ttl_minutes(conn: &Connection) -> i64 {
    conn.query_row("SELECT claim_ttl_minutes FROM projects LIMIT 1", [], |r| {
        r.get::<_, Option<i64>>(0)
    })
    .ok()
    .flatten()
    .filter(|minutes| *minutes > 0)
    .unwrap_or(DEFAULT_CLAIM_TTL_MINUTES)
}

/// WIP 上限默认值：一个人同时压着几张没做完的卡。
///
/// 并行链一多，人就会领一堆、每张只推进 10%，然后所有人都在等别人的 90%。
/// 这种"看起来很忙"的状态，跟死锁的体感一模一样，但谁都找不到环——
/// 环不在依赖里，在人的注意力里。上限逼着先把一件事做到能交付。
pub const DEFAULT_MAX_ACTIVE_TASKS: i64 = 3;

pub fn max_active_tasks(conn: &Connection) -> i64 {
    conn.query_row("SELECT max_active_tasks FROM projects LIMIT 1", [], |r| {
        r.get::<_, Option<i64>>(0)
    })
    .ok()
    .flatten()
    .filter(|cap| *cap > 0)
    .unwrap_or(DEFAULT_MAX_ACTIVE_TASKS)
}

/// 手上还压着几张：领了没做完的算，blocked 不算——
/// 阻塞的卡他在等别人，不是他不干活，拿它占额度只会让人越等越死。
fn active_tasks_held(conn: &Connection, agent_id: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT code, title FROM tasks
          WHERE assignee = ?1 AND status IN ('claimed', 'in_progress')
          ORDER BY updated_at",
    )?;
    let rows = stmt
        .query_map(params![agent_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// 续租。调用方必须先确认「这张卡确实在这个人手里」，
/// 否则这里会变成「谁都能给别人的卡续命」。
fn renew_lease(conn: &Connection, task_id: &str) -> Result<()> {
    let ttl = lease_ttl_minutes(conn);
    let now = now_ts();
    conn.execute(
        "UPDATE tasks SET lease_expires_at = ?1, heartbeat_at = ?2 WHERE id = ?3",
        params![now + ttl * 60, now, task_id],
    )?;
    Ok(())
}

fn clear_lease(conn: &Connection, task_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE tasks SET lease_expires_at = NULL, heartbeat_at = NULL WHERE id = ?1",
        params![task_id],
    )?;
    Ok(())}

/// 手动心跳：长任务跑了几十分钟没碰账本时，用它把租约顶住。
/// 不写事件——心跳是节拍，不是事实，天天几十条会把审计流淹掉。
pub fn beat(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Task> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    let mine = task.assignee.as_deref() == Some(actor.id.as_str());
    // 主理人也能替不在场的人续一下：手一抖回收了，重建上下文比续一次贵得多
    if !mine && !crate::steward::is_steward(&tx, actor)? {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!("{} 不是你负责的卡，续不了它的租约", task.code),
        ));
    }
    if !matches!(
        task.status.as_str(),
        "claimed" | "in_progress" | "blocked" | "submitted" | "reviewing"
    ) {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("{} 当前状态为 {}，没有可续的租约", task.code, task.status),
        ));
    }

    renew_lease(&tx, &task.id)?;
    let updated = get(&tx, &task.code)?;
    tx.commit()?;
    Ok(updated)
}

#[derive(Debug, Clone, Serialize)]
pub struct Task {
    pub id: String,
    pub code: String,
    pub parent_id: Option<String>,
    pub parent_code: Option<String>,
    pub title: String,
    pub description: String,
    pub role: Option<String>,
    pub assignee: Option<String>,
    pub assignee_name: Option<String>,
    pub assignee_platform: Option<String>,
    pub priority: String,
    pub status: String,
    pub acceptance_criteria: Vec<String>,
    pub block_reason: Option<String>,
    pub milestone_id: Option<String>,
    pub milestone_code: Option<String>,
    pub review_mode: String,
    pub completed_by: Option<String>,
    pub completed_by_name: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub submitted_at: Option<i64>,
    pub completed_at: Option<i64>,
    /// 直接子任务总数 / 其中还没收尾的数量
    pub subtask_total: i64,
    pub subtask_open: i64,
    /// 领取租约到期时刻。NULL = 没有租约（未领取，或老数据未升级）
    pub lease_expires_at: Option<i64>,
    /// 最后一次心跳
    pub heartbeat_at: Option<i64>,
    /// 负责人之外主动加入的协作方
    pub participants: Vec<Participant>,
    /// 第几轮。round 1 是原始需求，之后每追加一次 +1
    pub round: i64,
    /// 内容版本号。建卡为 1，每次 update / append 加 1；每次变更都有快照
    pub version: i64,
}

impl Task {
    /// 负责人展示名：`老金 (doubao)`，未认领时给“待认领”
    pub fn assignee_display(&self) -> String {
        match &self.assignee_name {
            Some(name) => agents::display_identity(name, self.assignee_platform.as_deref()),
            None => "待认领".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Participant {
    pub agent_id: String,
    pub name: String,
    pub platform: Option<String>,
    pub role: Option<String>,
    pub joined_at: i64,
}

impl Participant {
    pub fn display(&self) -> String {
        agents::display_identity(&self.name, self.platform.as_deref())
    }
}

const COLS: &str = "t.id, t.code, t.parent_id, t.title, t.description, t.role, t.assignee,
                    t.priority, t.status, t.acceptance_criteria, t.block_reason, t.created_by,
                    t.created_at, t.updated_at, t.submitted_at, t.completed_at,
                    (SELECT name FROM agents WHERE agents.id = t.assignee) AS assignee_name,
                    (SELECT platform FROM agents WHERE agents.id = t.assignee) AS assignee_platform,
                    (SELECT code FROM tasks p WHERE p.id = t.parent_id) AS parent_code,
                    t.milestone_id,
                    (SELECT code FROM milestones WHERE milestones.id = t.milestone_id) AS milestone_code,
                    t.review_mode, t.completed_by,
                    (SELECT name FROM agents WHERE agents.id = t.completed_by) AS completed_by_name,
                    (SELECT COUNT(*) FROM tasks c WHERE c.parent_id = t.id) AS subtask_total,
                    (SELECT COUNT(*) FROM tasks c WHERE c.parent_id = t.id
                       AND c.status NOT IN ('completed', 'cancelled')) AS subtask_open,
                    t.lease_expires_at, t.heartbeat_at, t.round, t.version";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let criteria: String = row.get(9)?;
    Ok(Task {
        id: row.get(0)?,
        code: row.get(1)?,
        parent_id: row.get(2)?,
        parent_code: row.get(18)?,
        title: row.get(3)?,
        description: row.get(4)?,
        role: row.get(5)?,
        assignee: row.get(6)?,
        assignee_name: row.get(16)?,
        assignee_platform: row.get(17)?,
        priority: row.get(7)?,
        status: row.get(8)?,
        acceptance_criteria: serde_json::from_str(&criteria).unwrap_or_default(),
        block_reason: row.get(10)?,
        milestone_id: row.get(19)?,
        milestone_code: row.get(20)?,
        review_mode: row.get(21)?,
        completed_by: row.get(22)?,
        completed_by_name: row.get(23)?,
        created_by: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        submitted_at: row.get(14)?,
        completed_at: row.get(15)?,
        subtask_total: row.get(24)?,
        subtask_open: row.get(25)?,
        lease_expires_at: row.get(26)?,
        heartbeat_at: row.get(27)?,
        round: row.get(28)?,
        version: row.get(29)?,
        participants: Vec::new(),
    })
}

/// 一次查全表参与者，再按 task_id 分发，避免每条任务一次查询
fn attach_participants(conn: &Connection, tasks: &mut [Task]) -> Result<()> {
    if tasks.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare(
        "SELECT p.task_id, a.id, a.name, a.platform, p.role, p.joined_at
         FROM task_participants p JOIN agents a ON a.id = p.agent_id
         ORDER BY p.joined_at, a.name",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            Participant {
                agent_id: row.get(1)?,
                name: row.get(2)?,
                platform: row.get(3)?,
                role: row.get(4)?,
                joined_at: row.get(5)?,
            },
        ))
    })?;
    let mut grouped: std::collections::HashMap<String, Vec<Participant>> =
        std::collections::HashMap::new();
    for row in rows {
        let (task_id, participant) = row?;
        grouped.entry(task_id).or_default().push(participant);
    }
    for task in tasks.iter_mut() {
        if let Some(list) = grouped.get(&task.id) {
            task.participants = list.clone();
        }
    }
    Ok(())
}

/// 按 code（TASK-001）或 UUID 取任务
pub fn get(conn: &Connection, reference: &str) -> Result<Task> {
    let sql = format!("SELECT {COLS} FROM tasks t WHERE t.code = ?1 OR t.id = ?1");
    let mut task = conn.query_row(&sql, params![reference], from_row).optional()?.ok_or_else(|| {
        AppError::new(ErrorCode::TaskNotFound, format!("任务 {reference} 不存在"))
    })?;
    attach_participants(conn, std::slice::from_mut(&mut task))?;
    Ok(task)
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
    attach_participants(conn, &mut out)?;
    Ok(out)
}

/// 我参与（不是负责人）的任务
pub fn participating(conn: &Connection, actor: &Agent) -> Result<Vec<Task>> {
    let sql = format!(
        "SELECT {COLS} FROM tasks t
         JOIN task_participants p ON p.task_id = t.id
         WHERE p.agent_id = ?1
           AND t.status NOT IN ('completed', 'cancelled')
         ORDER BY CASE t.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 ELSE 3 END,
                  t.updated_at DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![actor.id], from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    attach_participants(conn, &mut out)?;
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
    attach_participants(conn, &mut out)?;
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

// ---------------------------------------------------------------- 字数上限

/// 任务卡的说明都有字数上限：写不下就说明该拆卡或另开一张，
/// 而不是把一张卡写成需求文档。旧数据不追溯，只约束新写入。
pub const TITLE_MAX: usize = 40;
pub const DESCRIPTION_MAX: usize = 500;
pub const ACCEPTANCE_ITEM_MAX: usize = 100;
pub const ACCEPTANCE_MAX: usize = 8;
/// task update 的 --reason 上限
pub const UPDATE_REASON_MAX: usize = 200;

fn check_len(field: &str, value: &str, max: usize) -> Result<()> {
    let n = value.chars().count();
    if n > max {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{field} {n} 字，超过上限 {max}（多 {} 字）；写精确一点", n - max),
        ));
    }
    Ok(())
}

/// 建卡与 update 共用的内容校验
fn validate_content(title: &str, description: &str, acceptance: &[String]) -> Result<()> {
    if title.trim().is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "任务标题不能为空"));
    }
    check_len("任务标题", title.trim(), TITLE_MAX)?;
    check_len("描述", description, DESCRIPTION_MAX)?;
    if acceptance.len() > ACCEPTANCE_MAX {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("验收标准 {} 条，超过上限 {ACCEPTANCE_MAX} 条", acceptance.len()),
        ));
    }
    for item in acceptance {
        if item.trim().is_empty() {
            return Err(AppError::new(ErrorCode::Usage, "验收标准不能有空条目"));
        }
        check_len("验收标准每一条", item, ACCEPTANCE_ITEM_MAX)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 版本快照

/// 一张卡在某个版本时的内容。用于 task_versions.snapshot。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub title: String,
    pub description: String,
    pub role: Option<String>,
    pub priority: String,
    pub acceptance: Vec<String>,
    pub review_mode: String,
    pub milestone: Option<String>,
    pub parent: Option<String>,
    pub round: i64,
    pub status: String,
}

impl TaskSnapshot {
    fn of(task: &Task) -> Self {
        Self {
            title: task.title.clone(),
            description: task.description.clone(),
            role: task.role.clone(),
            priority: task.priority.clone(),
            acceptance: task.acceptance_criteria.clone(),
            review_mode: task.review_mode.clone(),
            milestone: task.milestone_code.clone(),
            parent: task.parent_code.clone(),
            round: task.round,
            status: task.status.clone(),
        }
    }
}

/// 写一条版本快照。调用方必须保证 task.version 已经是新的版本号。
fn record_version(
    conn: &Connection,
    task: &Task,
    changed: &[String],
    reason: &str,
    actor_id: &str,
    at: i64,
) -> Result<()> {
    let snapshot = serde_json::to_string(&TaskSnapshot::of(task)).unwrap_or_else(|_| "{}".into());
    let changed = serde_json::to_string(changed).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO task_versions (id, task_id, version, snapshot, changed, reason, changed_by, changed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            uuid::Uuid::new_v4().to_string(),
            task.id,
            task.version,
            snapshot,
            changed,
            reason,
            actor_id,
            at
        ],
    )?;
    Ok(())
}

/// 建任务需要的全部输入。参数一多就用结构体，免得调用点靠位置猜意思
pub struct NewTask<'a> {
    pub title: &'a str,
    pub role: Option<&'a str>,
    pub priority: &'a str,
    pub description: &'a str,
    pub acceptance: &'a [String],
    /// 挂在哪条任务下：有它就是子任务
    pub parent: Option<&'a str>,
    /// 归属里程碑：不给就跟着父任务走
    pub milestone: Option<&'a str>,
    /// cross / self / auto
    pub review_mode: &'a str,
}

pub fn create(conn: &mut Connection, actor: &Agent, new: &NewTask<'_>) -> Result<Task> {
    validate_content(new.title, new.description, new.acceptance)?;
    validate_priority(new.priority)?;
    if !REVIEW_MODES.contains(&new.review_mode) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("审核方式必须是 {} 之一，收到 {}", REVIEW_MODES.join(" / "), new.review_mode),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // 父任务存在才能挂；已经收尾的任务下面不该再长新枝
    let parent = match new.parent {
        Some(reference) => {
            let parent = get(&tx, reference)?;
            if matches!(parent.status.as_str(), "completed" | "cancelled") {
                return Err(AppError::new(
                    ErrorCode::TaskStateInvalid,
                    format!("{} 已经 {}，不能再挂子任务", parent.code, parent.status),
                ));
            }
            Some(parent)
        }
        None => None,
    };

    // 里程碑归属：显式指定优先，否则继承父任务
    let milestone_ref = new.milestone.map(str::to_string).or_else(|| {
        parent.as_ref().and_then(|p| p.milestone_code.clone())
    });
    let milestone = match milestone_ref.as_deref() {
        Some(reference) => Some(crate::milestones::get(&tx, reference)?),
        None => None,
    };

    // 锁了的里程碑就是终点：不接受新卡，也不接受新子任务
    crate::milestones::ensure_open_for_new_task(
        &tx,
        milestone.as_ref(),
        parent.as_ref().map(|p| p.code.as_str()),
    )?;

    let code = next_code(&tx, "task", "TASK")?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ts();
    let criteria = serde_json::to_string(new.acceptance).unwrap_or_else(|_| "[]".to_string());

    tx.execute(
        "INSERT INTO tasks (id, code, parent_id, title, description, role, priority, status,
                            acceptance_criteria, milestone_id, review_mode, created_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'available', ?8, ?9, ?10, ?11, ?12, ?12)",
        params![
            id,
            code,
            parent.as_ref().map(|p| p.id.clone()),
            new.title.trim(),
            new.description,
            new.role,
            new.priority,
            criteria,
            milestone.as_ref().map(|m| m.id.clone()),
            new.review_mode,
            actor.id,
            now
        ],
    )?;

    // 第一轮就是原始需求。它一旦写下就不再改写——
    // 后来的改动都以「新的一轮」存在，历史因此可读。
    tx.execute(
        "INSERT INTO task_rounds (id, task_id, round, what, status, opened_by, opened_at)
         VALUES (?1, ?2, 1, ?3, 'open', ?4, ?5)",
        params![uuid::Uuid::new_v4().to_string(), id, new.title.trim(), actor.id, now],
    )?;

    // 建卡即 v1：第一份快照，理由写「建卡」
    let created = get(&tx, &code)?;
    record_version(&tx, &created, &[], "建卡", &actor.id, now)?;

    let event_id = events::append(
        &tx,
        "TASK_CREATED",
        &actor.id,
        "task",
        &id,
        json!({
            "code": code,
            "title": new.title,
            "role": new.role,
            "priority": new.priority,
            "parent": parent.as_ref().map(|p| p.code.clone()),
            "milestone": milestone.as_ref().map(|m| m.code.clone()),
            "review_mode": new.review_mode,
        }),
    )?;

    let mut recipients = Vec::new();
    if let Some(role) = new.role {
        let mut stmt = tx.prepare("SELECT id FROM agents WHERE role = ?1 AND id <> ?2")?;
        let ids = stmt.query_map(params![role, actor.id], |r| r.get::<_, String>(0))?;
        for id in ids {
            recipients.push(id?);
        }
    }
    // 父任务的负责人与参与者都该知道下面多了张卡
    if let Some(parent) = &parent {
        if let Some(assignee) = &parent.assignee {
            recipients.push(assignee.clone());
        }
        recipients.push(parent.created_by.clone());
        for participant in &parent.participants {
            recipients.push(participant.agent_id.clone());
        }
    }
    events::notify(&tx, event_id, &recipients)?;

    tx.commit()?;
    Ok(created)
}

/// 直接子任务，按创建顺序
pub fn subtasks(conn: &Connection, task_id: &str) -> Result<Vec<Task>> {
    let sql = format!(
        "SELECT {COLS} FROM tasks t WHERE t.parent_id = ?1 ORDER BY t.created_at, t.code"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![task_id], from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    attach_participants(conn, &mut out)?;
    Ok(out)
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

/// 编排权：创建者 / 有审核角色的人 / 现任主理人。
///
/// 主理人有编排权，但没有验收权——他能改派、能取消、能调优先级，
/// 不能替别人点「这活干完了」。取消是可逆的（重开一张就行），
/// 验收是不可逆的（把没做好的东西记成做完了），这两件事不该由同一个人做。
fn can_orchestrate(conn: &Connection, actor: &Agent, created_by: &str) -> Result<bool> {
    if can_review(actor, created_by) {
        return Ok(true);
    }
    crate::steward::is_steward(conn, actor)
}

fn ensure_permission(conn: &Connection, actor: &Agent, task: &Task, op: Op) -> Result<()> {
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
        Op::Review | Op::Reject | Op::Complete => {
            let is_assignee = task.assignee.as_deref() == Some(actor.id.as_str());
            // 独立任务（self / auto）自己收尾，不需要找第二个人来背这一跳
            let self_review = matches!(task.review_mode.as_str(), "self" | "auto");
            if can_review(actor, &task.created_by) || (self_review && is_assignee) {
                Ok(())
            } else if self_review {
                Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    format!(
                        "{} 是独立任务，只有负责人自己、创建者或 reviewer / human / lead 能验收",
                        task.code
                    ),
                ))
            } else {
                Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    format!(
                        "{} 需要别人验收：创建者或 reviewer / human / lead 才能执行；\
                         想自己收尾就把任务建成 --review self",
                        task.code
                    ),
                ))
            }
        }
        // 取消是可逆动作：卡回到 cancelled，重开一张就行，所以编排者能做。
        Op::Cancel => {
            if can_orchestrate(conn, actor, &task.created_by)? {
                Ok(())
            } else {
                Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    format!(
                        "{} 只有创建者、reviewer / human / lead 或项目主理人能取消",
                        task.code
                    ),
                ))
            }
        }
        Op::Release => {
            if task.assignee.as_deref() == Some(actor.id.as_str())
                || can_orchestrate(conn, actor, &task.created_by)?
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
    ensure_permission(&tx, actor, &task, op)?;

    let from = task.status.clone();
    if !op.allowed_from().contains(&from.as_str()) {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("任务 {} 当前状态为 {from}，不能执行 {}", task.code, op.label()),
        )
        .with_details(json!({"status": from, "allowed_from": op.allowed_from()})));
    }

    let now = now_ts();
    // auto 任务提交即完成，中间不插"等别人来审"这一跳
    let auto_done = op == Op::Submit && task.review_mode == "auto";
    let target = if auto_done { "completed" } else { op.target() };

    // WIP 上限：只在领新卡时拦。已经握在手里的卡继续推进，不受影响。
    if op == Op::Claim {
        let cap = max_active_tasks(&tx);
        let held = active_tasks_held(&tx, &actor.id)?;
        if held.len() as i64 >= cap {
            let list = held
                .iter()
                .map(|(code, _)| code.as_str())
                .collect::<Vec<_>>()
                .join("、");
            return Err(AppError::new(
                ErrorCode::TaskLimitReached,
                format!(
                    "{} 手上还有 {} 张没做完（{list}），上限 {cap}。\
                     先交一张再领，或者把不需要的 release 掉",
                    actor.name,
                    held.len()
                ),
            )
            .with_details(json!({
                "held": held.iter().map(|(code, title)| json!({"code": code, "title": title})).collect::<Vec<_>>(),
                "cap": cap,
            })));
        }
    }

    // 子任务没做完不许收父任务：这是"防遗漏"的最后一颗螺丝
    if op == Op::Complete || auto_done {
        let mut stmt = tx.prepare(
            "SELECT code FROM tasks WHERE parent_id = ?1
               AND status NOT IN ('completed', 'cancelled') ORDER BY code",
        )?;
        let open: Vec<String> = stmt
            .query_map(params![task.id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !open.is_empty() {
            return Err(AppError::new(
                ErrorCode::TaskStateInvalid,
                format!(
                    "{} 还有 {} 个子任务没收尾：{}。先把它们做完或 cancel，再收父任务",
                    task.code,
                    open.len(),
                    open.join("、")
                ),
            )
            .with_details(json!({"open_subtasks": open})));
        }
    }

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
        Op::Submit if auto_done => tx.execute(
            "UPDATE tasks SET status='completed', submitted_at=?1, completed_at=?1,
                             completed_by=?2, updated_at=?1
             WHERE id=?3 AND status=?4",
            params![now, actor.id, task.id, from],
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
            "UPDATE tasks SET status='completed', completed_at=?1, completed_by=?2, updated_at=?1
             WHERE id=?3 AND status=?4",
            params![now, actor.id, task.id, from],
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

    // 租约跟着状态走：手里有活就续上，收尾了就摘掉。
    // 摘掉很重要——留着到期时间，下一轮扫描会把它当成"曾经有人持有"，
    // 日志里多一条莫名其妙的回收记录。
    // 判断依据是"落到哪儿"而不是"走的哪个动作"：auto 任务提交即完成，
    // 走的是 Submit，结果同样是终态。
    if matches!(target, "completed" | "cancelled") {
        clear_lease(&tx, &task.id)?;
    } else {
        renew_lease(&tx, &task.id)?;
    }

    // 收尾就把这一轮关上：rounds 里 open 表示"这一轮还没结清"，
    // 干完了还挂着 open，下一轮追加时就分不清哪一段是没做完的。
    if target == "completed" {
        tx.execute(
            "UPDATE task_rounds SET status='closed', closed_at=?1, closed_by=?2
              WHERE task_id=?3 AND status='open'",
            params![now, actor.id, task.id],
        )?;
    }

    let event_id = events::append(
        &tx,
        if auto_done { "TASK_COMPLETED" } else { op.event_type() },
        &actor.id,
        "task",
        &task.id,
        json!({
            "code": task.code,
            "from": from,
            "to": target,
            "reason": reason,
            "auto": auto_done,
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
    // 参与者跟负责人一样会收到状态变化，协同才成立
    for participant in &task.participants {
        recipients.push(participant.agent_id.clone());
    }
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
    force: bool,
) -> Result<Task> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    if !can_orchestrate(&tx, actor, &task.created_by)? {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有任务创建者、human / reviewer / lead 或项目主理人可以指派任务",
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

    // 下班是明确的声明，不是缺省：声明了不接活还把卡塞过去，等于让卡烂在他名下。
    // 默认拒绝，`--force` 覆盖（「派给他，明天他上班再干」是合理场景）。
    if target.is_off_duty() && !force {
        let note = target.duty_note().unwrap_or_else(|| "已下班".to_string());
        return Err(AppError::new(
            ErrorCode::AgentOffDuty,
            format!(
                "{}（{note}），不给他派活；确实要派就加 --force，卡会挂在他名下等到他上班",
                target.name
            ),
        )
        .with_details(json!({"agent": target.name, "off_duty_at": target.off_duty_at, "reason": target.off_duty_reason})));
    }

    // 派活也看 WIP 上限：硬塞过去，他手里就多一张推进不动的卡，
    // 而这张卡在别人眼里是「有人在处理」——最贵的一种假象。
    // --force 表示「我知道他满着，还是要给」，比如提前把下周的活放他名下。
    if !force {
        let cap = max_active_tasks(&tx);
        let held = active_tasks_held(&tx, &target.id)?;
        if held.len() as i64 >= cap {
            let list = held
                .iter()
                .map(|(code, _)| code.as_str())
                .collect::<Vec<_>>()
                .join("、");
            return Err(AppError::new(
                ErrorCode::TaskLimitReached,
                format!(
                    "{} 手上还有 {} 张没做完（{list}），上限 {cap}。要硬派就加 --force",
                    target.name,
                    held.len()
                ),
            )
            .with_details(json!({"agent": target.name, "cap": cap})));
        }
    }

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

    // 空投也要给租约：卡落到某人名下那一刻就开始计时，
    // 他不管就到期回收，免得"指了个已离职的人"把卡锁死
    renew_lease(&tx, &task.id)?;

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
    for participant in &task.participants {
        recipients.push(participant.agent_id.clone());
    }
    recipients.retain(|r| r != &actor.id);
    events::notify(&tx, event_id, &recipients)?;

    let updated = get(&tx, &task.code)?;
    tx.commit()?;
    Ok(updated)
}

/// 转让负责人：和 assign 的分工是——
/// assign 是管理员空投（只对 available / claimed），transfer 是负责人交棒（开工后也行）。
/// 两个 Agent 撞到同一张卡上时，必须有办法把"我做完的东西 + 归属"一起交出去，
/// 否则只能 submit → complete 把重复劳动坐实，协同就烂在这。
pub fn transfer(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    to_name: &str,
    reason: &str,
) -> Result<Task> {
    if reason.trim().is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "transfer 需要 --reason 说明转手原因（会写进事件流）",
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    let is_assignee = task.assignee.as_deref() == Some(actor.id.as_str());
    // 主理人改派是断环的主要手段：A 等 B 的产物，把 B 那张卡换个人，
    // 比让两边继续互相解释为什么卡住了快得多。
    if !is_assignee && !can_orchestrate(&tx, actor, &task.created_by)? {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!("{} 不是由 {} 负责，且无权转让", task.code, actor.name),
        ));
    }

    if !matches!(
        task.status.as_str(),
        "claimed" | "in_progress" | "blocked" | "submitted"
    ) {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!(
                "任务 {} 当前状态为 {}，只有 claimed / in_progress / blocked / submitted 可以转让；\
                 还没开工就换人用 assign，不想干了用 release",
                task.code, task.status
            ),
        ));
    }

    let previous = task.assignee.clone().ok_or_else(|| {
        AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("{} 还没有负责人，用 assign 指派", task.code),
        )
    })?;

    let target = agents::find_by_name(&tx, to_name)?
        .ok_or_else(|| AppError::new(ErrorCode::AgentNotFound, format!("Agent {to_name} 不存在")))?;
    if target.id == previous {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{} 的负责人已经是 {}，无需转让", task.code, target.name),
        ));
    }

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

    let previous_name = task
        .assignee_name
        .clone()
        .unwrap_or_else(|| previous.clone());
    let now = now_ts();
    // 状态原样保留：已开工的仍然在开工，被上游挡着的仍然算阻塞，换的只是人
    let changed = tx.execute(
        "UPDATE tasks SET assignee=?1, updated_at=?2 WHERE id=?3 AND assignee=?4",
        params![target.id, now, task.id, previous],
    )?;
    if changed != 1 {
        return Err(AppError::new(
            ErrorCode::TaskAlreadyClaimed,
            format!("任务 {} 的负责人刚被别人改掉，转让失败", task.code),
        ));
    }

    // 交棒同时把租约交给接手的人：不然新负责人刚接手就顶着一个快过期的租约
    renew_lease(&tx, &task.id)?;

    let event_id = events::append(
        &tx,
        "TASK_TRANSFERRED",
        &actor.id,
        "task",
        &task.id,
        json!({
            "code": task.code,
            "from": previous_name,
            "to": target.name,
            "status": task.status,
            "reason": reason,
        }),
    )?;

    let mut recipients = vec![target.id.clone(), previous.clone()];
    recipients.push(task.created_by.clone());
    for participant in &task.participants {
        recipients.push(participant.agent_id.clone());
    }
    recipients.retain(|r| r != &actor.id);
    events::notify(&tx, event_id, &recipients)?;

    let updated = get(&tx, &task.code)?;
    tx.commit()?;
    Ok(updated)
}

// ---------------------------------------------------------------- 参与者

/// 任务还在推进中才允许加入；已完成/已取消的任务不再扩充协作面
fn joinable(status: &str) -> bool {
    !matches!(status, "completed" | "cancelled")
}

/// 后来者主动加入任务，成为参与者。
/// 参与者不接管负责人职责，只是共享上下文、收通知、可以留消息。
pub fn join_task(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    role: Option<&str>,
) -> Result<Task> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    if !joinable(&task.status) {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("任务 {} 已 {}，不能再加入", task.code, task.status),
        ));
    }
    if task.assignee.as_deref() == Some(actor.id.as_str()) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{} 就是 {} 的负责人，无需再以参与者身份加入", actor.display(), task.code),
        ));
    }
    if task.participants.iter().any(|p| p.agent_id == actor.id) {
        // 幂等：重复加入不报错，只刷新角色
        if let Some(role) = role {
            tx.execute(
                "UPDATE task_participants SET role = ?1 WHERE task_id = ?2 AND agent_id = ?3",
                params![role, task.id, actor.id],
            )?;
        }
        let updated = get(&tx, &task.code)?;
        tx.commit()?;
        return Ok(updated);
    }

    tx.execute(
        "INSERT INTO task_participants (task_id, agent_id, role, joined_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![task.id, actor.id, role, now_ts()],
    )?;

    let event_id = events::append(
        &tx,
        "TASK_PARTICIPANT_JOINED",
        &actor.id,
        "task",
        &task.id,
        json!({"code": task.code, "participant": actor.display(), "role": role}),
    )?;

    let mut recipients = vec![task.created_by.clone()];
    if let Some(assignee) = &task.assignee {
        recipients.push(assignee.clone());
    }
    for participant in &task.participants {
        recipients.push(participant.agent_id.clone());
    }
    recipients.retain(|r| r != &actor.id);
    events::notify(&tx, event_id, &recipients)?;

    let updated = get(&tx, &task.code)?;
    tx.commit()?;
    Ok(updated)
}

/// 退出任务：本人可以退，创建者 / human / reviewer / lead 也能踢人
pub fn leave_task(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    target: Option<&str>,
) -> Result<Task> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    let leaving = match target {
        Some(name) if name != actor.name => {
            if !can_review(actor, &task.created_by) {
                return Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    "只有任务创建者或 human / reviewer / lead 可以把别人移出任务",
                ));
            }
            let agent = agents::find_by_name(&tx, name)?.ok_or_else(|| {
                AppError::new(ErrorCode::AgentNotFound, format!("Agent {name} 不存在"))
            })?;
            agent.id
        }
        _ => actor.id.clone(),
    };

    if !task.participants.iter().any(|p| p.agent_id == leaving) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{} 不在 {} 的参与者里", target.unwrap_or(&actor.name), task.code),
        ));
    }

    tx.execute(
        "DELETE FROM task_participants WHERE task_id = ?1 AND agent_id = ?2",
        params![task.id, leaving],
    )?;

    let event_id = events::append(
        &tx,
        "TASK_PARTICIPANT_LEFT",
        &actor.id,
        "task",
        &task.id,
        json!({"code": task.code, "participant": leaving}),
    )?;

    let mut recipients = vec![task.created_by.clone(), leaving];
    if let Some(assignee) = &task.assignee {
        recipients.push(assignee.clone());
    }
    recipients.retain(|r| r != &actor.id);
    events::notify(&tx, event_id, &recipients)?;

    let updated = get(&tx, &task.code)?;
    tx.commit()?;
    Ok(updated)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DeletedTask {
    pub code: String,
    pub title: String,
    pub status: String,
    pub created_by_name: Option<String>,
    pub assignee_name: Option<String>,
    pub purged_events: i64,
}

/// 物理删除一张任务卡。给脏数据用：cancel 只是把状态推到 cancelled，卡和事件都还在。
///
/// 默认保留事件，只补一条 TASK_DELETED 墓碑（带完整快照），事后能查出谁在什么时候删了什么。
/// `purge_events` 会连这条实体的事件一起物理删除——那是唯一允许动 event 表的入口，
/// 必须显式开启，且在同一个事务里临时摘掉 append-only 触发器。
pub fn delete(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    reason: &str,
    purge_events: bool,
) -> Result<DeletedTask> {
    if reason.trim().is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "delete 需要 --reason 说明为什么要删（墓碑事件要留原因）",
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    if !can_review(actor, &task.created_by) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有任务创建者或 human / reviewer / lead 可以删除任务",
        ));
    }

    let created_by_name: Option<String> = tx
        .query_row(
            "SELECT name FROM agents WHERE id = ?1",
            params![task.created_by],
            |r| r.get(0),
        )
        .optional()?;

    let mut purged_events = 0i64;
    if purge_events {
        purged_events = tx.query_row(
            "SELECT COUNT(*) FROM events WHERE entity_id = ?1",
            params![task.id],
            |r| r.get(0),
        )?;
        tx.execute("DROP TRIGGER IF EXISTS events_no_delete", [])?;
        tx.execute("DELETE FROM events WHERE entity_id = ?1", params![task.id])?;
        tx.execute_batch(
            "CREATE TRIGGER events_no_delete BEFORE DELETE ON events
             BEGIN
                 SELECT RAISE(ABORT, 'events is append-only');
             END;",
        )?;
    }

    // 子表交给外键：依赖/参与者 CASCADE，消息与子任务置空
    let changed = tx.execute("DELETE FROM tasks WHERE id = ?1", params![task.id])?;
    if changed != 1 {
        return Err(AppError::new(
            ErrorCode::TaskNotFound,
            format!("任务 {} 在删除时已不存在", task.code),
        ));
    }

    events::append(
        &tx,
        "TASK_DELETED",
        &actor.id,
        "task",
        &task.id,
        json!({
            "code": task.code,
            "title": task.title,
            "status": task.status,
            "created_by": created_by_name,
            "assignee": task.assignee_name,
            "reason": reason.trim(),
            "purged_events": purged_events,
        }),
    )?;

    tx.commit()?;

    Ok(DeletedTask {
        code: task.code,
        title: task.title,
        status: task.status,
        created_by_name,
        assignee_name: task.assignee_name,
        purged_events,
    })
}

// ---------------------------------------------------------------- 续轮

/// 一轮的 what 上限。够写清楚一句要求，不够写一份需求文档——
/// 写不下的说明该另开一张卡，而不是把卡继续拉长。
pub const APPEND_WHAT_MAX: usize = 280;

/// 超过几轮就提示拆卡。三轮之后的追加通常不是"再改一点"，
/// 而是这张卡一开始就没分清边界。
pub const APPEND_WARN_ROUND: i64 = 3;

/// 超过告警轮数时给的一句话
pub const APPEND_WARN_HINT: &str = "通常说明这张卡一开始就没分清边界，考虑拆成两张";

#[derive(Debug, Clone, Serialize)]
pub struct Round {
    pub round: i64,
    pub what: String,
    pub status: String,
    pub opened_at: i64,
    pub closed_at: Option<i64>,
    pub opened_by: Option<String>,
    pub closed_by: Option<String>,
}

pub fn rounds(conn: &Connection, task_id: &str) -> Result<Vec<Round>> {
    let mut stmt = conn.prepare(
        "SELECT r.round, r.what, r.status, r.opened_at, r.closed_at,
                (SELECT name FROM agents WHERE agents.id = r.opened_by),
                (SELECT name FROM agents WHERE agents.id = r.closed_by)
           FROM task_rounds r WHERE r.task_id = ?1 ORDER BY r.round",
    )?;
    let rows = stmt
        .query_map(params![task_id], |row| {
            Ok(Round {
                round: row.get(0)?,
                what: row.get(1)?,
                status: row.get(2)?,
                opened_at: row.get(3)?,
                closed_at: row.get(4)?,
                opened_by: row.get(5)?,
                closed_by: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// 追加一轮：原卡继续，不另开。
///
/// 三种状态三种处理：
///   - completed：复活回 available，负责人清空（上一轮做完的人未必是这一轮该做的人）
///   - available / claimed / in_progress / blocked：直接加一轮要求，状态不动
///   - submitted / reviewing：先验收或退回，一轮没结清时不叠加新要求
pub fn append(conn: &mut Connection, actor: &Agent, reference: &str, what: &str) -> Result<Task> {
    let what = what.trim();
    if what.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "append 需要 --what 写清这一轮要做什么",
        ));
    }
    if what.chars().count() > APPEND_WHAT_MAX {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!(
                "这一轮的要求 {} 字，超过上限 {APPEND_WHAT_MAX}；\
                 写不下就说明该另开一张卡",
                what.chars().count()
            ),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    let mine = task.assignee.as_deref() == Some(actor.id.as_str());
    if !mine && !can_orchestrate(&tx, actor, &task.created_by)? {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!(
                "{} 不是由 {} 负责。想做改动：负责人/创建者/主理人可以直接 append，\
                 其他情况用 `team task note {} --body \"...\"` 留一条，等主理人定性",
                task.code, actor.name, task.code
            ),
        ));
    }

    let from = task.status.clone();
    if matches!(from.as_str(), "submitted" | "reviewing") {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("{} 正在验收，先把这一轮收掉（complete 或 reject）再追加", task.code),
        ));
    }
    if from == "cancelled" {
        return Err(AppError::new(
            ErrorCode::TaskStateInvalid,
            format!("{} 已取消，取消的卡不续轮：另开一张说得更清楚", task.code),
        ));
    }

    let now = now_ts();
    let round = task.round + 1;

    tx.execute(
        "UPDATE task_rounds SET status='closed', closed_at=?1, closed_by=?2
          WHERE task_id=?3 AND status='open'",
        params![now, actor.id, task.id],
    )?;
    tx.execute(
        "INSERT INTO task_rounds (id, task_id, round, what, status, opened_by, opened_at)
         VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6)",
        params![
            uuid::Uuid::new_v4().to_string(),
            task.id,
            round,
            what,
            actor.id,
            now
        ],
    )?;

    let revived = from == "completed";
    if revived {
        // 复活：回到待认领，租约与完成痕迹一起清掉。
        // 上一轮的完成记录留在 events 与 rounds 里，不会丢。
        tx.execute(
            "UPDATE tasks SET status='available', assignee=NULL, round=?1, updated_at=?2,
                             version=version+1,
                             block_reason=NULL, lease_expires_at=NULL, heartbeat_at=NULL,
                             submitted_at=NULL, completed_at=NULL, completed_by=NULL
             WHERE id=?3 AND status='completed'",
            params![round, now, task.id],
        )?;
    } else {
        tx.execute(
            "UPDATE tasks SET round=?1, updated_at=?2, version=version+1 WHERE id=?3",
            params![round, now, task.id],
        )?;
    }

    // 每追加一轮也是一次内容变更：版本 +1，写快照，what 就是理由
    let updated = get(&tx, &task.code)?;
    record_version(&tx, &updated, &["round".to_string()], what, &actor.id, now)?;

    let event_id = events::append(
        &tx,
        "TASK_APPENDED",
        &actor.id,
        "task",
        &task.id,
        json!({
            "code": task.code,
            "round": round,
            "version": updated.version,
            "what": what,
            "from": from,
            "revived": revived,
        }),
    )?;

    let mut recipients = vec![task.created_by.clone()];
    if let Some(assignee) = &task.assignee {
        recipients.push(assignee.clone());
    }
    recipients.extend(task.participants.iter().map(|p| p.agent_id.clone()));
    if let Some(steward) = crate::steward::steward_id(&tx)? {
        recipients.push(steward);
    }
    recipients.retain(|r| r != &actor.id);
    recipients.sort();
    recipients.dedup();
    events::notify(&tx, event_id, &recipients)?;

    tx.commit()?;
    Ok(updated)
}

// ---------------------------------------------------------------- 修改任务（update）与版本历史

/// 一次 update 要改的字段。None = 不动；Some = 改成这个值（相同会被忽略、全相同会拒）。
#[derive(Debug, Clone, Default)]
pub struct TaskPatch<'a> {
    pub title: Option<&'a str>,
    pub description: Option<&'a str>,
    /// 给了就是整套替换验收标准
    pub acceptance: Option<&'a [String]>,
    pub priority: Option<&'a str>,
    pub role: Option<&'a str>,
    pub review_mode: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FieldChange {
    pub field: String,
    pub from: Value,
    pub to: Value,
}

/// 改任务内容：必须写理由，版本 +1，写快照，通知相关人。
///
/// 只改内容字段（title / description / acceptance / priority / role / review_mode）；
/// 状态流转、负责人、父任务、里程碑各有自己的命令，不从这里走。
pub fn update(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    reason: &str,
    patch: &TaskPatch<'_>,
) -> Result<(Task, Vec<FieldChange>)> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "task update 必须带 --reason：为什么改，事后复盘靠它",
        ));
    }
    check_len("修改理由", reason, UPDATE_REASON_MAX)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = get(&tx, reference)?;

    let mine = task.assignee.as_deref() == Some(actor.id.as_str());
    if !mine && !can_orchestrate(&tx, actor, &task.created_by)? {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!(
                "{} 不是由 {} 负责。想改内容：负责人/创建者/主理人可以直接 update，\
                 其他情况用 `team task note {} --body \"...\"` 留一条，等主理人定性",
                task.code, actor.name, task.code
            ),
        ));
    }

    match task.status.as_str() {
        "submitted" | "reviewing" => {
            return Err(AppError::new(
                ErrorCode::TaskStateInvalid,
                format!("{} 正在验收，先验收或退回（complete / reject）再改内容", task.code),
            ));
        }
        "completed" => {
            return Err(AppError::new(
                ErrorCode::TaskStateInvalid,
                format!(
                    "{} 已完成。要接着改内容用 `team task append {} --what \"...\"`，\
                     会把它复活成新的一轮",
                    task.code, task.code
                ),
            ));
        }
        "cancelled" => {
            return Err(AppError::new(
                ErrorCode::TaskStateInvalid,
                format!("{} 已取消，改内容没有意义：另开一张说得更清楚的", task.code),
            ));
        }
        _ => {}
    }

    // 先把目标值都算出来（没给的保持原值），再统一校验、逐字段比对
    let new_title = patch.title.map(|t| t.trim().to_string()).unwrap_or_else(|| task.title.clone());
    let new_description = patch
        .description
        .map(|d| d.to_string())
        .unwrap_or_else(|| task.description.clone());
    let new_acceptance = patch
        .acceptance
        .map(|a| a.to_vec())
        .unwrap_or_else(|| task.acceptance_criteria.clone());
    let new_priority = patch.priority.map(|p| p.to_string()).unwrap_or_else(|| task.priority.clone());
    let new_role_raw = patch
        .role
        .map(|r| r.to_string())
        .unwrap_or_else(|| task.role.clone().unwrap_or_default());
    let new_review = patch.review_mode.map(|r| r.to_string()).unwrap_or_else(|| task.review_mode.clone());

    validate_content(&new_title, &new_description, &new_acceptance)?;
    validate_priority(&new_priority)?;
    if !REVIEW_MODES.contains(&new_review.as_str()) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("审核方式必须是 {} 之一，收到 {new_review}", REVIEW_MODES.join(" / ")),
        ));
    }
    if patch.role.is_some() && new_role_raw.trim().is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "角色不能是空字符串；不改角色就别传 --role"));
    }
    let new_role = if new_role_raw.trim().is_empty() {
        None
    } else {
        Some(new_role_raw.trim().to_string())
    };

    let mut changes: Vec<FieldChange> = Vec::new();
    if new_title != task.title {
        changes.push(FieldChange { field: "title".into(), from: json!(task.title), to: json!(new_title) });
    }
    if new_description != task.description {
        changes.push(FieldChange {
            field: "description".into(),
            from: json!(task.description),
            to: json!(new_description),
        });
    }
    if new_acceptance != task.acceptance_criteria {
        changes.push(FieldChange {
            field: "acceptance".into(),
            from: json!(task.acceptance_criteria),
            to: json!(new_acceptance),
        });
    }
    if new_priority != task.priority {
        changes.push(FieldChange { field: "priority".into(), from: json!(task.priority), to: json!(new_priority) });
    }
    if new_role != task.role {
        changes.push(FieldChange { field: "role".into(), from: json!(task.role), to: json!(new_role) });
    }
    if new_review != task.review_mode {
        changes.push(FieldChange {
            field: "review_mode".into(),
            from: json!(task.review_mode),
            to: json!(new_review),
        });
    }

    if changes.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "没有任何字段实际变化：update 至少要改一项（--title / --description / --accept / --priority / --role / --review）",
        ));
    }

    let now = now_ts();
    let criteria = serde_json::to_string(&new_acceptance).unwrap_or_else(|_| "[]".into());
    tx.execute(
        "UPDATE tasks SET title=?1, description=?2, priority=?3, role=?4,
                          acceptance_criteria=?5, review_mode=?6,
                          updated_at=?7, version=version+1
         WHERE id=?8",
        params![
            new_title,
            new_description,
            new_priority,
            new_role,
            criteria,
            new_review,
            now,
            task.id
        ],
    )?;

    let updated = get(&tx, &task.code)?;
    let changed_fields: Vec<String> = changes.iter().map(|c| c.field.clone()).collect();
    record_version(&tx, &updated, &changed_fields, reason, &actor.id, now)?;

    let event_id = events::append(
        &tx,
        "TASK_UPDATED",
        &actor.id,
        "task",
        &task.id,
        json!({
            "code": task.code,
            "version": updated.version,
            "reason": reason,
            "changed": changes,
        }),
    )?;

    let mut recipients = vec![task.created_by.clone()];
    if let Some(assignee) = &task.assignee {
        recipients.push(assignee.clone());
    }
    recipients.extend(task.participants.iter().map(|p| p.agent_id.clone()));
    if let Some(steward) = crate::steward::steward_id(&tx)? {
        recipients.push(steward);
    }
    recipients.retain(|r| r != &actor.id);
    recipients.sort();
    recipients.dedup();
    events::notify(&tx, event_id, &recipients)?;

    tx.commit()?;
    Ok((updated, changes))
}

/// 一条版本历史
#[derive(Debug, Clone, Serialize)]
pub struct VersionEntry {
    pub version: i64,
    pub reason: String,
    pub changed: Vec<String>,
    pub changed_by: String,
    pub changed_by_name: Option<String>,
    pub changed_at: i64,
    pub snapshot: Value,
}

/// 这张卡的所有版本，从 v1 到当前版本
pub fn history(conn: &Connection, task: &Task) -> Result<Vec<VersionEntry>> {
    let mut stmt = conn.prepare(
        "SELECT v.version, v.reason, v.changed, v.changed_by,
                (SELECT name FROM agents WHERE agents.id = v.changed_by), v.changed_at, v.snapshot
           FROM task_versions v
          WHERE v.task_id = ?1
          ORDER BY v.version ASC",
    )?;
    let rows = stmt.query_map(params![task.id], |row| {
        let changed_raw: String = row.get(2)?;
        let snapshot_raw: String = row.get(6)?;
        Ok(VersionEntry {
            version: row.get(0)?,
            reason: row.get(1)?,
            changed: serde_json::from_str(&changed_raw).unwrap_or_default(),
            changed_by: row.get(3)?,
            changed_by_name: row.get(4)?,
            changed_at: row.get(5)?,
            snapshot: serde_json::from_str(&snapshot_raw).unwrap_or(Value::Null),
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}
