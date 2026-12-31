//! 项目主理人（steward）：任务图的唯一编排者。
//!
//! 它不是门卫。Agent 之间照旧互派任务，用户照旧直连干活的人，
//! 主理人不拦任何一条通道。它只做三件事：
//!
//! 1. **定当前目标**（focus）—— 同时推进的链越少，互等的组合越少；
//!    这是预防，比事后检测死锁便宜一个数量级
//! 2. **编排任务** —— 改派、拆合、调优先级（后续里程碑）
//! 3. **断死锁** —— 回收僵尸持有者、把超时的等待抢到自己手上裁决（后续里程碑）
//!
//! 身份存在 `projects.steward_agent_id`，而不是角色名。角色是自由字符串，
//! 两个 Agent 都能给自己写上 `steward`；一个 id 只能指一个人。

use crate::agents::{self, Agent};
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

/// 目标一句话。80 字符封顶：再长就不是目标，是文档。
pub const FOCUS_TEXT_MAX: usize = 80;
/// 验收标准比目标宽松一点，因为它要写「怎么算完」
pub const FOCUS_ACCEPT_MAX: usize = 160;

/// 用户的代理身份。这套 CLI 里没有独立的「用户」账号，
/// 能代表用户拍板的只有 `human` 角色——审核、锁里程碑、定案都用它。
const HUMAN_ROLE: &str = "human";

#[derive(Debug, Clone, Serialize)]
pub struct Focus {
    pub text: String,
    pub acceptance: Option<String>,
    /// 设定者的 id 与名字（名字是查出来的，设定者可能已经注销）
    pub set_by: Option<String>,
    pub set_by_name: Option<String>,
    pub set_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StewardState {
    /// 当前主理人，NULL 表示还没任命
    pub agent: Option<Agent>,
    /// 这任主理人是什么时候接的（最近一次 STEWARD_ASSIGNED 事件）
    pub since: Option<i64>,
    pub focus: Option<Focus>,
}

pub fn is_human(actor: &Agent) -> bool {
    actor.role.as_deref() == Some(HUMAN_ROLE)
}

fn human_only(action: &str) -> AppError {
    AppError::new(
        ErrorCode::PermissionDenied,
        format!("{action}只能由 human 执行：主理人代表用户编排整个项目，不能由 Agent 自封"),
    )
}

// ---------------------------------------------------------------- 身份

/// 当前主理人的 id。项目只有一行，查它。
pub fn steward_id(conn: &Connection) -> Result<Option<String>> {
    let id: Option<Option<String>> = conn
        .query_row("SELECT steward_agent_id FROM projects LIMIT 1", [], |r| r.get(0))
        .optional()?;
    Ok(id.flatten())
}

pub fn steward(conn: &Connection) -> Result<Option<Agent>> {
    match steward_id(conn)? {
        Some(id) => agents::find_by_id(conn, &id),
        None => Ok(None),
    }
}

pub fn is_steward(conn: &Connection, actor: &Agent) -> Result<bool> {
    Ok(steward_id(conn)?.as_deref() == Some(actor.id.as_str()))
}

/// 编排动作的闸门。所有「改图」的命令都先过这里，
/// 而不是各自散落一句 `if role == "steward"`——那样迟早有一条漏掉。
/// 主理人本人或者 human（用户的代理，随时能接回来）都放行。
#[allow(dead_code)] // M2 起的改派 / 取消命令用它，先落在这里免得散落各处
pub fn require(conn: &Connection, actor: &Agent, action: &str) -> Result<()> {
    if is_steward(conn, actor)? || is_human(actor) {
        return Ok(());
    }
    let current = steward(conn)?;
    let who = match &current {
        Some(agent) => format!("当前主理人是 {}", agent.name),
        None => "这个项目还没有主理人".to_string(),
    };
    Err(AppError::new(
        ErrorCode::PermissionDenied,
        format!(
            "{action}要主理人才能做（{who}）。\
             需要编排就让他做；主理人失联，由 human 用 `team steward take` 换人"
        ),
    )
    .with_details(json!({
        "action": action,
        "steward": current.as_ref().map(|a| a.name.clone()),
        "is_steward": false,
    })))
}

/// 接任主理人。
///
/// 规则只有两条，都是为了「不能被自封」：
/// - 还没人当：只有 human 能任命（用户授权从这里开始）
/// - 已经有人当：只有 human 能顶替，且必须说明原因，写进事件流
pub fn take(conn: &mut Connection, actor: &Agent, reason: Option<&str>) -> Result<Agent> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = steward(&tx)?;

    if let Some(current) = &current {
        if current.id == actor.id {
            // 重复接任不算错误，幂等返回
            tx.commit()?;
            return Ok(current.clone());
        }
        if !is_human(actor) {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "主理人已经是 {}。换人只能由 human 做——不然谁都能把自己写上去，\
                     编排权就没有意义了",
                    current.name
                ),
            ));
        }
    } else if !is_human(actor) {
        return Err(human_only("任命第一任主理人"));
    }

    let reason = reason.map(str::trim).filter(|r| !r.is_empty());
    tx.execute(
        "UPDATE projects SET steward_agent_id = ?1",
        params![actor.id],
    )?;
    let event_id = events::append(
        &tx,
        "STEWARD_ASSIGNED",
        &actor.id,
        "project",
        &actor.id,
        json!({
            "to": actor.name,
            "from": current.as_ref().map(|a| a.name.clone()),
            "reason": reason,
        }),
    )?;

    let mut recipients = vec![actor.id.clone()];
    if let Some(previous) = &current {
        // 被顶替的人必须知道：否则他还在按旧身份发号施令
        recipients.push(previous.id.clone());
    }
    events::notify(&tx, event_id, &recipients)?;

    tx.commit()?;
    Ok(actor.clone())
}

/// 把主理人交给别人。当前主理人或 human 都能执行。
pub fn transfer(conn: &mut Connection, actor: &Agent, to_name: &str, reason: &str) -> Result<Agent> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = steward(&tx)?;
    let mine = current.as_ref().map(|a| a.id == actor.id).unwrap_or(false);
    if !mine && !is_human(actor) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有当前主理人或 human 能转移主理人",
        ));
    }

    let target = agents::find_by_name(&tx, to_name)?.ok_or_else(|| {
        AppError::new(ErrorCode::AgentNotFound, format!("项目里没有叫 {to_name} 的 Agent"))
    })?;
    if current.as_ref().map(|a| a.id == target.id).unwrap_or(false) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{} 已经是主理人了", target.name),
        ));
    }

    let reason = reason.trim();
    if reason.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "换主理人要说明原因：这条会被写进事件流，事后复盘靠它",
        ));
    }

    tx.execute(
        "UPDATE projects SET steward_agent_id = ?1",
        params![target.id],
    )?;
    let event_id = events::append(
        &tx,
        "STEWARD_ASSIGNED",
        &actor.id,
        "project",
        &target.id,
        json!({
            "to": target.name,
            "from": current.as_ref().map(|a| a.name.clone()),
            "reason": reason,
            "by": actor.name,
        }),
    )?;
    let mut recipients = vec![target.id.clone()];
    if let Some(previous) = &current {
        recipients.push(previous.id.clone());
    }
    events::notify(&tx, event_id, &recipients)?;

    tx.commit()?;
    Ok(target)
}

// ---------------------------------------------------------------- 当前目标

pub fn focus(conn: &Connection) -> Result<Option<Focus>> {
    let row: Option<(Option<String>, Option<String>, Option<String>, Option<i64>)> = conn
        .query_row(
            "SELECT focus_text, focus_acceptance, focus_set_by, focus_set_at
               FROM projects LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let Some((text, acceptance, set_by, set_at)) = row else {
        return Ok(None);
    };
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Ok(None);
    };

    let set_by_name = match &set_by {
        Some(id) => agents::find_by_id(conn, id)?.map(|a| a.name),
        None => None,
    };
    Ok(Some(Focus { text, acceptance, set_by, set_by_name, set_at }))
}

/// 设定当前目标。主理人或 human。
///
/// 每次设定都写事件，并把变化广播给全员：
/// 目标是所有人判断「这张卡还要不要做」的依据，悄悄换了等于没人知道。
pub fn set_focus(
    conn: &mut Connection,
    actor: &Agent,
    text: &str,
    acceptance: Option<&str>,
) -> Result<Focus> {
    let mine = is_steward(conn, actor)?;
    if !mine && !is_human(actor) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有主理人或 human 能改当前目标。项目往哪走不能每人都写一笔",
        ));
    }

    let text = text.trim();
    if text.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "目标不能为空：一句话说清这一阶段在做什么",
        ));
    }
    if text.chars().count() > FOCUS_TEXT_MAX {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("目标最多 {FOCUS_TEXT_MAX} 字（现在是 {} 字）。再长就不是目标，是文档", text.chars().count()),
        ));
    }
    let acceptance = acceptance.map(str::trim).filter(|a| !a.is_empty());
    if let Some(accept) = acceptance {
        if accept.chars().count() > FOCUS_ACCEPT_MAX {
            return Err(AppError::new(
                ErrorCode::Usage,
                format!("验收标准最多 {FOCUS_ACCEPT_MAX} 字（现在是 {} 字）", accept.chars().count()),
            ));
        }
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = focus(&tx)?;
    let now = now_ts();
    tx.execute(
        "UPDATE projects SET focus_text = ?1, focus_acceptance = ?2, focus_set_by = ?3, focus_set_at = ?4",
        params![text, acceptance, actor.id, now],
    )?;
    let event_id = events::append(
        &tx,
        "FOCUS_SET",
        &actor.id,
        "project",
        "focus",
        json!({
            "text": text,
            "acceptance": acceptance,
            "previous": previous.as_ref().map(|f| f.text.clone()),
        }),
    )?;

    // 广播：除自己以外的所有人。目标变了，所有人都要重新判断手上的活
    let recipients: Vec<String> =
        agents::list(&tx)?.into_iter().map(|a| a.id).filter(|id| id != &actor.id).collect();
    events::notify(&tx, event_id, &recipients)?;

    tx.commit()?;
    focus(conn)?.ok_or_else(|| AppError::new(ErrorCode::Internal, "目标写入后读取失败"))
}

/// 清掉当前目标。没有目标也是一种状态：说明这一段是散的，属于例外。
pub fn clear_focus(conn: &mut Connection, actor: &Agent) -> Result<Option<String>> {
    let mine = is_steward(conn, actor)?;
    if !mine && !is_human(actor) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "只有主理人或 human 能清掉当前目标",
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = focus(&tx)?;
    let Some(previous) = previous else {
        tx.commit()?;
        return Ok(None);
    };

    tx.execute(
        "UPDATE projects SET focus_text = NULL, focus_acceptance = NULL,
                            focus_set_by = NULL, focus_set_at = NULL",
        [],
    )?;
    let event_id = events::append(
        &tx,
        "FOCUS_CLEARED",
        &actor.id,
        "project",
        "focus",
        json!({ "previous": previous.text }),
    )?;
    let recipients: Vec<String> =
        agents::list(&tx)?.into_iter().map(|a| a.id).filter(|id| id != &actor.id).collect();
    events::notify(&tx, event_id, &recipients)?;

    tx.commit()?;
    Ok(Some(previous.text))
}

/// 一整块状态，给 `team steward` 和看板用
pub fn state(conn: &Connection) -> Result<StewardState> {
    let agent = steward(conn)?;
    let since = conn
        .query_row(
            "SELECT created_at FROM events WHERE type = 'STEWARD_ASSIGNED' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    Ok(StewardState { agent, since, focus: focus(conn)? })
}

// ---------------------------------------------------------------- tick

/// 阻塞超过多久算「该裁决了」。写在代码里而不是配置：
/// 这个值调来调去只会让人忘记它存在，20 分钟是个够用的默认。
pub const WAIT_ESCALATE_MINUTES: i64 = 20;

#[derive(Debug, Clone, Serialize)]
pub struct Reclaim {
    pub code: String,
    pub title: String,
    /// 原来的负责人（可能已经不在）
    pub owner: Option<String>,
    /// 过期多久（秒）
    pub overdue_secs: i64,
    pub from_status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Unblock {
    pub code: String,
    pub title: String,
    /// 回到谁名下；None 表示回到待认领
    pub to_owner: Option<String>,
    pub to_status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StaleBlock {
    pub code: String,
    pub title: String,
    pub owner: Option<String>,
    pub blocked_secs: i64,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TickReport {
    pub dry_run: bool,
    /// 回收的僵尸持有者
    pub reclaimed: Vec<Reclaim>,
    /// 依赖已完成、被自动解开的阻塞
    pub unblocked: Vec<Unblock>,
    /// 阻塞太久、又不是依赖造成的：只能由人来判
    pub stale_blocked: Vec<StaleBlock>,
    /// 相互等待的 Agent 对（消息层面）
    pub mutual_waits: Vec<String>,
    /// 互锁告警：达到阈值的互等 / 成环尝试 / 双向阻塞（含仍活跃的旧告警）
    pub deadlocks: Vec<crate::deadlock::Warning>,
    /// 当前目标；None 表示没定
    pub focus: Option<String>,
    /// 现在就能干的卡（没被 hard 依赖挡住、没人领）
    pub ready: Vec<String>,
}

/// 一轮调度：只做机械判断，不做需要人拍板的事。
///
/// 顺序固定、可重入：同一份数据跑两遍，第二遍应当什么都不做。
/// `dry_run` 打印「这一轮会做什么」，不落库——调参和排障靠它。
pub fn tick(
    conn: &mut Connection,
    actor: &Agent,
    dry_run: bool,
    deadlock_threshold: crate::deadlock::Threshold,
) -> Result<TickReport> {
    require(conn, actor, "跑 tick（扫租约、解阻塞）")?;
    let now = now_ts();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // 1. 过期租约：人走了，卡还挂着 —— 这是最典型的「持有并等待」
    let mut reclaimed = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT t.id, t.code, t.title, t.status, t.assignee, t.created_by, t.lease_expires_at,
                    (SELECT name FROM agents WHERE agents.id = t.assignee)
               FROM tasks t
              WHERE t.lease_expires_at IS NOT NULL AND t.lease_expires_at < ?1
                AND t.status IN ('claimed', 'in_progress', 'blocked', 'submitted', 'reviewing')
              ORDER BY t.lease_expires_at",
        )?;
        let rows = stmt.query_map(params![now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        for row in rows {
            let (id, code, title, from_status, assignee, created_by, expired_at, owner_name) = row?;
            reclaimed.push(Reclaim {
                code: code.clone(),
                title,
                owner: owner_name,
                overdue_secs: (now - expired_at).max(0),
                from_status: from_status.clone(),
            });
            if dry_run {
                continue;
            }
            tx.execute(
                "UPDATE tasks SET status = 'available', assignee = NULL, block_reason = NULL,
                                  lease_expires_at = NULL, heartbeat_at = NULL, updated_at = ?1
                 WHERE id = ?2 AND status = ?3",
                params![now, id, from_status],
            )?;
            let event_id = events::append(
                &tx,
                "TASK_LEASE_EXPIRED",
                &actor.id,
                "task",
                &id,
                json!({
                    "code": code,
                    "from": from_status,
                    "to": "available",
                    "assignee": assignee,
                    "expired_at": expired_at,
                    "overdue_secs": now - expired_at,
                }),
            )?;
            // 原负责人必须知道：他可能还在做，回来发现卡没了得能看懂为什么
            let mut recipients: Vec<String> = Vec::new();
            if let Some(assignee) = assignee {
                recipients.push(assignee);
            }
            recipients.push(created_by);
            recipients.push(actor.id.clone());
            events::notify(&tx, event_id, &recipients)?;
        }
    }

    // 2. 依赖已经做完、但卡还挂着 blocked：机械解开，不必等人
    //    没有登记依赖的阻塞不算这一类 —— 那可能是等外部确认，自动解开就是帮倒忙
    let mut unblocked = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT t.id, t.code, t.title, t.assignee, t.updated_at
               FROM tasks t
              WHERE t.status = 'blocked'
                AND EXISTS (SELECT 1 FROM task_dependencies d WHERE d.task_id = t.id)
                AND NOT EXISTS (SELECT 1 FROM task_dependencies d
                                  JOIN tasks u ON u.id = d.depends_on
                                 WHERE d.task_id = t.id AND d.dependency_type = 'hard'
                                   AND u.status NOT IN ('completed', 'cancelled'))
              ORDER BY t.updated_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (id, code, title, assignee) = row?;
            // 有人负责就还给他（回到 claimed），没人负责才回到待认领
            let (to_status, to_owner) = match assignee {
                Some(owner) => ("claimed", Some(owner)),
                None => ("available", None),
            };
            unblocked.push(Unblock {
                code: code.clone(),
                title,
                to_owner: to_owner.clone(),
                to_status: to_status.to_string(),
            });
            if dry_run {
                continue;
            }
            tx.execute(
                "UPDATE tasks SET status = ?1, block_reason = NULL, updated_at = ?2
                 WHERE id = ?3 AND status = 'blocked'",
                params![to_status, now, id],
            )?;
            let event_id = events::append(
                &tx,
                "TASK_UNBLOCKED",
                &actor.id,
                "task",
                &id,
                json!({
                    "code": code,
                    "from": "blocked",
                    "to": to_status,
                    "by": "deps-resolved",
                }),
            )?;
            let mut recipients = Vec::new();
            if let Some(owner) = to_owner {
                recipients.push(owner);
            }
            events::notify(&tx, event_id, &recipients)?;
        }
    }

    // 3. 阻塞太久又没人登记依赖：这是需要裁决的那一类，只报告不动手。
    //    自动改派在这里会帮倒忙 —— 仲裁的前提是先看清谁在等谁。
    let mut stale_blocked = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT t.code, t.title, t.updated_at, t.block_reason,
                    (SELECT name FROM agents WHERE agents.id = t.assignee)
               FROM tasks t
              WHERE t.status = 'blocked'
                AND t.updated_at < ?1
              ORDER BY t.updated_at",
        )?;
        let rows = stmt.query_map(params![now - WAIT_ESCALATE_MINUTES * 60], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        for row in rows {
            let (code, title, updated_at, reason, owner) = row?;
            stale_blocked.push(StaleBlock {
                code,
                title,
                owner,
                blocked_secs: (now - updated_at).max(0),
                reason,
            });
        }
    }

    // 4. 消息层面的互等：两边都停在对对方的一句话上，谁也不会动
    let mutual_waits = match crate::views::open_threads(&tx, actor) {
        Ok(threads) => crate::views::mutual_waits(&threads),
        Err(_) => Vec::new(),
    };

    // 4b. 互锁信号按阈值升级：只告警（写 DEADLOCK_WARNING、通知双方与主理人），不自动解
    let deadlocks = crate::deadlock::scan(&tx, actor, deadlock_threshold, now)?;

    // 5. 现在就能干的卡：给派活和「我该做什么」一个共同口径
    let ready = {
        let mut stmt = tx.prepare(
            "SELECT t.code FROM tasks t
              WHERE t.status = 'available'
                AND NOT EXISTS (SELECT 1 FROM task_dependencies d
                                  JOIN tasks u ON u.id = d.depends_on
                                 WHERE d.task_id = t.id AND d.dependency_type = 'hard'
                                   AND u.status NOT IN ('completed', 'cancelled'))
              ORDER BY CASE t.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                                       WHEN 'normal' THEN 2 ELSE 3 END, t.created_at
              LIMIT 20",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let report = TickReport {
        dry_run,
        reclaimed,
        unblocked,
        stale_blocked,
        mutual_waits,
        deadlocks,
        focus: focus(&tx)?.map(|f| f.text),
        ready,
    };

    if dry_run {
        // 只演示，不落库：事务整体回滚，连事件都不留
        tx.rollback()?;
    } else {
        tx.commit()?;
    }
    Ok(report)
}
