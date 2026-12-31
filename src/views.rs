use crate::agents::Agent;
use crate::decisions::{self, Decision};
use crate::deps;
use crate::error::Result;
use crate::messages::{self, Message};
use crate::tasks::{self, Task};
use crate::util::ago;
use rusqlite::{params, Connection};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Inbox {
    pub current_tasks: Vec<Task>,
    pub participating_tasks: Vec<Task>,
    pub pending_messages: Vec<Message>,
    /// 我欠别人的回复 / 别人欠我的回复，按线程聚合
    pub open_threads: Vec<OpenThread>,
    pub notifications: Vec<Notice>,
    pub blocked: Vec<Task>,
    pub recent_events: Vec<Notice>,
    /// 还没填的坑，全员共享，顺手带进收件箱
    pub open_pits: Vec<crate::pits::Pit>,
}

/// 一条还没闭环的会话线程。
///
/// 这是整个「沟通」功能的支点：`acknowledged` 只说明「我念过这条」，
/// 念过不等于办完。欠条把「事没办」变成账本上的一行，于是 Agent 不需要
/// 记得回来收 —— 它跑的任意一条命令都会把它顶到眼前。
#[derive(Debug, Clone, Serialize)]
pub struct OpenThread {
    /// owed（我欠）| waiting（我在等）
    pub role: String,
    pub peer: String,
    pub subject: String,
    /// 线程里的消息条数
    pub count: i64,
    /// 直接 reply / decline 的目标（欠条是最老的那条，等待是最新的那条）
    pub reply_to: String,
    pub oldest_at: i64,
    pub newest_at: i64,
    pub task_code: Option<String>,
    /// 对方当初说要什么
    pub expects: Option<String>,
}

impl OpenThread {
    pub fn is_owed(&self) -> bool {
        self.role == "owed"
    }
}

/// 欠条只看询问类消息：被提问、被交办、被要求审查、被拦住了。
///
/// `response` / `notification` 不产生欠条 —— 别人回你一句「我倾向 B」，你不欠他什么。
/// 否则每一轮闲聊都会留一条永远挂着、谁也不欠的账，欠条就变成了噪音。
struct ThreadRow {
    code: String,
    root: String,
    to: String,
    from_name: Option<String>,
    to_name: Option<String>,
    msg_type: String,
    subject: String,
    created_at: i64,
    expects: Option<String>,
    task_code: Option<String>,
}

/// 未闭环会话，按线程根聚合。
///
/// 判定只看**线程里最新的一条**：它是询问类、且没结案，就产生一张欠条 ——
/// 发件人是我就算「我在等」，收件人是我就算「我欠着」。回一句 `response`
/// 就把这条线静下来了，不需要谁再去点「已处理」。
pub fn open_threads(conn: &Connection, actor: &Agent) -> Result<Vec<OpenThread>> {
    let mut stmt = conn.prepare(
        "SELECT m.code, COALESCE(m.root_id, m.id), m.to_agent,
                (SELECT name FROM agents WHERE agents.id = m.from_agent) AS from_name,
                (SELECT name FROM agents WHERE agents.id = m.to_agent) AS to_name,
                m.type, m.subject, m.created_at, m.expects,
                (SELECT code FROM tasks WHERE tasks.id = m.task_id) AS task_code
           FROM messages m
          WHERE (m.to_agent = ?1 OR m.from_agent = ?1)
            AND m.closed_at IS NULL
            AND m.status NOT IN ('resolved', 'closed')
          ORDER BY m.created_at ASC, m.code ASC",
    )?;
    let rows = stmt
        .query_map(params![actor.id], |row| {
            Ok(ThreadRow {
                code: row.get(0)?,
                root: row.get(1)?,
                to: row.get(2)?,
                from_name: row.get(3)?,
                to_name: row.get(4)?,
                msg_type: row.get(5)?,
                subject: row.get(6)?,
                created_at: row.get(7)?,
                expects: row.get(8)?,
                task_code: row.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<ThreadRow>> =
        std::collections::HashMap::new();
    for row in rows {
        if !groups.contains_key(&row.root) {
            order.push(row.root.clone());
        }
        groups.entry(row.root.clone()).or_default().push(row);
    }

    let mut out: Vec<OpenThread> = Vec::new();
    for root in order {
        let group = match groups.remove(&root) {
            Some(group) => group,
            None => continue,
        };
        // 只有最新的那条算数：它被回了，这条线就静了
        let anchor = match group.last() {
            Some(last) => last,
            None => continue,
        };
        if !messages::needs_reply(&anchor.msg_type) {
            continue;
        }
        let role = if anchor.to == actor.id { "owed" } else { "waiting" };
        let peer = if role == "owed" {
            anchor.from_name.clone()
        } else {
            anchor.to_name.clone()
        }
        .unwrap_or_else(|| "?".to_string());
        // 线程总轮数要单独数：结果集只含未结案的行，规模不等于往来次数
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE COALESCE(root_id, id) = ?1",
                params![root],
                |r| r.get(0),
            )
            .unwrap_or(group.len() as i64);
        out.push(OpenThread {
            role: role.to_string(),
            peer,
            subject: anchor.subject.clone(),
            count,
            reply_to: anchor.code.clone(),
            oldest_at: anchor.created_at,
            newest_at: anchor.created_at,
            task_code: anchor.task_code.clone(),
            expects: anchor.expects.clone(),
        });
    }

    // 欠我的排在前面，同档里最老的先处理
    out.sort_by(|a, b| {
        let rank = |t: &OpenThread| if t.is_owed() { 0 } else { 1 };
        (rank(a), a.oldest_at).cmp(&(rank(b), b.oldest_at))
    });
    Ok(out)
}

/// 互等检测：我等的这个人，正好也在等我。两边都挂住就是死锁，谁都不会动。
pub fn mutual_waits(threads: &[OpenThread]) -> Vec<String> {
    let owed: Vec<&str> = threads.iter().filter(|t| t.is_owed()).map(|t| t.peer.as_str()).collect();
    threads
        .iter()
        .filter(|t| !t.is_owed() && owed.contains(&t.peer.as_str()))
        .map(|t| t.peer.clone())
        .collect()
}

// ---------------------------------------------------------------- 全局视角

/// 一条未闭环的会话，**不分你我**。给人看的：谁在等谁、等什么。
///
/// `OpenThread` 的 role/peer 是相对某个 actor 的（我欠 / 我在等），TUI 没有
/// 「我」，所以另立一个不带视角的结构。判定口径与 `open_threads` 完全一致：
/// 只看线程里最新那条，且必须是询问类。
#[derive(Debug, Clone)]
pub struct GlobalThread {
    /// 线程根
    pub root: String,
    /// 最新那条（决定这条线算不算欠着）
    pub anchor_code: String,
    pub from_name: String,
    pub to_name: String,
    pub msg_type: String,
    pub subject: String,
    pub expects: Option<String>,
    pub task_code: Option<String>,
    /// 线程里的消息条数
    pub count: i64,
    pub created_at: i64,
}

/// 全项目未闭环的会话。**只读**，给 TUI 用。
pub fn open_threads_all(conn: &Connection) -> Result<Vec<GlobalThread>> {
    let mut stmt = conn.prepare(
        "SELECT m.code, COALESCE(m.root_id, m.id), m.type, m.subject, m.expects,
                m.created_at,
                COALESCE((SELECT name FROM agents WHERE agents.id = m.from_agent), '?') AS from_name,
                COALESCE((SELECT name FROM agents WHERE agents.id = m.to_agent), '?') AS to_name,
                (SELECT code FROM tasks WHERE tasks.id = m.task_id) AS task_code
           FROM messages m
          WHERE m.closed_at IS NULL
            AND m.status NOT IN ('resolved', 'closed')
          ORDER BY m.created_at ASC, m.code ASC",
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    // 按线程根聚合，保持「最新那条」的语义：结果集按时间升序，组内最后一条就是锚点
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<_>> = std::collections::HashMap::new();
    for row in rows {
        if !groups.contains_key(&row.1) {
            order.push(row.1.clone());
        }
        groups.entry(row.1.clone()).or_default().push(row);
    }

    let mut out = Vec::new();
    for root in order {
        let group = match groups.remove(&root) {
            Some(group) => group,
            None => continue,
        };
        let anchor = match group.last() {
            Some(last) => last,
            None => continue,
        };
        if !messages::needs_reply(&anchor.2) {
            continue;
        }
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE COALESCE(root_id, id) = ?1",
                params![root],
                |r| r.get(0),
            )
            .unwrap_or(group.len() as i64);
        out.push(GlobalThread {
            root,
            anchor_code: anchor.0.clone(),
            msg_type: anchor.2.clone(),
            subject: anchor.3.clone(),
            expects: anchor.4.clone(),
            created_at: anchor.5,
            from_name: anchor.6.clone(),
            to_name: anchor.7.clone(),
            task_code: anchor.8.clone(),
            count,
        });
    }
    // 最老的排前面：拖得越久越该有人管
    out.sort_by_key(|t| t.created_at);
    Ok(out)
}

/// 全局互等：A 等 B 的同时 B 也在等 A。返回 (A, B) 对，A < B 去重。
///
/// 这是**只有人能拍板**的状态：两个 Agent 都挂着，谁也不会先动。
pub fn mutual_waits_all(threads: &[GlobalThread]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for a in threads {
        for b in threads {
            if a.from_name == b.to_name && a.to_name == b.from_name && a.from_name != a.to_name {
                let pair = if a.from_name < b.from_name {
                    (a.from_name.clone(), b.from_name.clone())
                } else {
                    (b.from_name.clone(), a.from_name.clone())
                };
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
        }
    }
    pairs
}

#[derive(Debug, Clone, Serialize)]
pub struct Notice {
    pub event_id: i64,
    #[serde(rename = "type")]
    pub event_type: String,
    pub entity_id: String,
    pub created_at: i64,
    pub summary: String,
}

fn my_open_tasks(conn: &Connection, actor: &Agent) -> Result<Vec<Task>> {
    let all = tasks::list(conn, None, None, None)?;
    Ok(all
        .into_iter()
        .filter(|t| t.assignee.as_deref() == Some(actor.id.as_str()))
        .filter(|t| matches!(t.status.as_str(), "claimed" | "in_progress" | "blocked" | "reviewing"))
        .collect())
}

fn notices(conn: &Connection, actor: &Agent, limit: i64) -> Result<Vec<Notice>> {
    collect_notices(conn, actor, None, limit)
}

/// 只取还没投递过的。`status` 由 `events::acknowledge_*` 维护：
/// `wait` 拿到一条、命令尾巴带出一条，都算投递过。
fn unhandled_notices(conn: &Connection, actor: &Agent, limit: i64) -> Result<Vec<Notice>> {
    collect_notices(conn, actor, Some("pending"), limit)
}

fn collect_notices(
    conn: &Connection,
    actor: &Agent,
    status: Option<&str>,
    limit: i64,
) -> Result<Vec<Notice>> {
    let mut sql = String::from(
        "SELECT e.id, e.type, e.actor,
                (SELECT name FROM agents WHERE agents.id = e.actor) AS actor_name,
                e.entity_type, e.entity_id, e.payload, e.created_at
         FROM notifications n JOIN events e ON e.id = n.event_id
         WHERE n.recipient = ?1",
    );
    if status.is_some() {
        sql.push_str(" AND n.status = ?2 ORDER BY e.id DESC LIMIT ?3");
    } else {
        sql.push_str(" ORDER BY e.id DESC LIMIT ?2");
    }
    let mut stmt = conn.prepare(&sql)?;
    let limit = limit.max(0);
    let mut out = Vec::new();
    match status {
        Some(s) => {
            let rows = stmt.query_map(params![actor.id, s, limit], |row| notice_row(conn, row))?;
            for row in rows {
                out.push(row?);
            }
        }
        None => {
            let rows = stmt.query_map(params![actor.id, limit], |row| notice_row(conn, row))?;
            for row in rows {
                out.push(row?);
            }
        }
    }
    Ok(out)
}

/// 通知摘要直接复用事件流的「人话」翻译：`MESSAGE_CREATED · 3s 前` 这种原始事件名
/// 对 Agent 没有信息量，还和别处的说法对不上。
fn notice_row(conn: &Connection, row: &rusqlite::Row<'_>) -> rusqlite::Result<Notice> {
    let raw: String = row.get(6)?;
    let event = crate::wait::Event {
        id: row.get(0)?,
        event_type: row.get(1)?,
        actor: row.get(2)?,
        actor_name: row.get(3)?,
        entity_type: row.get(4)?,
        entity_id: row.get(5)?,
        payload: serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null),
        created_at: row.get(7)?,
    };
    Ok(Notice {
        event_id: event.id,
        event_type: event.event_type.clone(),
        entity_id: event.entity_id.clone(),
        created_at: event.created_at,
        summary: crate::wait::describe(conn, &event),
    })
}

pub fn inbox(conn: &Connection, actor: &Agent) -> Result<Inbox> {
    let current_tasks = my_open_tasks(conn, actor)?;
    // 参与但不由我负责的任务：别和"我的活"混在一起
    let participating_tasks: Vec<Task> = tasks::participating(conn, actor)?
        .into_iter()
        .filter(|t| t.assignee.as_deref() != Some(actor.id.as_str()))
        .collect();
    let pending_messages = messages::list(conn, actor, true, None)?;
    let open_threads = open_threads(conn, actor)?;
    let blocked = current_tasks.iter().filter(|t| t.status == "blocked").cloned().collect();
    let all = notices(conn, actor, 10)?;
    // 未处理的直接由 status 判定，不再逐条回查——通知的「已读」只有这一个真相
    let unhandled = unhandled_notices(conn, actor, 10)?;
    let recent_events = all.into_iter().take(5).collect();
    // 坑对所有人都开着，收件箱里给个近况，省得每条命令都去独立查
    let open_pits = crate::pits::list(conn, Some("open"), None)?
        .into_iter()
        .take(5)
        .collect();

    Ok(Inbox {
        current_tasks,
        participating_tasks,
        pending_messages,
        open_threads,
        notifications: unhandled,
        blocked,
        recent_events,
        open_pits,
    })
}

#[derive(Debug, Serialize)]
pub struct Suggestion {
    pub kind_of: String,
    pub label: String,
    pub detail: String,
}

/// 只给建议，不动手
pub fn next_steps(conn: &Connection, actor: &Agent) -> Result<Vec<Suggestion>> {
    let mut out = Vec::new();

    for task in my_open_tasks(conn, actor)? {
        match task.status.as_str() {
            "in_progress" => out.push(Suggestion {
                kind_of: "continue".into(),
                label: format!("继续 {}", task.code),
                detail: task.title.clone(),
            }),
            "blocked" => {
                let blockers = deps::blockers(conn, &task.id)?;
                if blockers.is_empty() {
                    out.push(Suggestion {
                        kind_of: "unblock".into(),
                        label: format!("重开 {}", task.code),
                        detail: format!("{}（阻塞已解除）", task.title),
                    });
                }
            }
            "claimed" => out.push(Suggestion {
                kind_of: "start".into(),
                label: format!("开始 {}", task.code),
                detail: task.title.clone(),
            }),
            _ => {}
        }
    }

    // 高优先级可执行任务：角色匹配 + hard 依赖全部就绪
    let mut candidates: Vec<Task> = Vec::new();
    for task in tasks::available_for(conn, actor)? {
        if deps::unsatisfied_hard(conn, &task.id)? == 0 {
            candidates.push(task);
        }
    }
    candidates.sort_by_key(|t| match t.priority.as_str() {
        "urgent" => 0,
        "high" => 1,
        "normal" => 2,
        _ => 3,
    });
    for task in candidates.into_iter().take(3) {
        out.push(Suggestion {
            kind_of: "pick".into(),
            label: format!("可认领 {}", task.code),
            detail: format!("[{}] {}", task.priority, task.title),
        });
    }

    for thread in open_threads(conn, actor)?.into_iter().filter(|t| t.is_owed()) {
        out.push(Suggestion {
            kind_of: "reply".into(),
            label: format!("回复 {}", thread.reply_to),
            detail: format!(
                "来自 {}：{}{}",
                thread.peer,
                thread.subject,
                thread
                    .expects
                    .as_deref()
                    .map(|e| format!("（他要：{e}）"))
                    .unwrap_or_default()
            ),
        });
    }

    Ok(out)
}

// ---------------------------------------------------------------- context

/// 近似 token：CJK 按 1，其余按 4 字符 1
pub fn estimate_tokens(text: &str) -> usize {
    let mut tokens = 0usize;
    let mut ascii = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            tokens += 1;
        }
    }
    tokens + ascii.div_ceil(4)
}

#[derive(Debug, Serialize)]
pub struct Budget {
    pub limit: Option<usize>,
    pub used: usize,
    pub truncated: bool,
    pub dropped: Vec<String>,
}

struct Section {
    name: &'static str,
    /// 越大越先被丢
    drop_rank: u8,
    body: String,
}

pub fn context(
    conn: &Connection,
    root: &std::path::Path,
    actor: &Agent,
    task_ref: Option<&str>,
    limit: Option<usize>,
) -> Result<(String, Budget)> {
    let mut sections: Vec<Section> = Vec::new();

    // 人类手写的项目背景，永远排在最前面
    let project_md = crate::project::state_dir(root).join("context").join("project.md");
    let background = std::fs::read_to_string(&project_md).unwrap_or_default();
    if !background.trim().is_empty() {
        let trimmed = background.trim();
        sections.push(Section {
            name: "项目背景",
            drop_rank: 2,
            body: format!("{trimmed}\n\n"),
        });
    }

    let focus = match task_ref {
        Some(reference) => Some(tasks::get(conn, reference)?),
        None => None,
    };

    let mut core = String::new();
    if let Some(task) = &focus {
        core.push_str(&format!("## {} {}\n\n", task.code, task.title));
        core.push_str(&format!(
            "- 状态: {} · 优先级: {} · 负责: {}\n",
            task.status,
            task.priority,
            task.assignee_display()
        ));
        if !task.participants.is_empty() {
            let names: Vec<String> = task.participants.iter().map(|p| p.display()).collect();
            core.push_str(&format!("- 参与者: {}\n", names.join("、")));
        }
        if !task.description.trim().is_empty() {
            core.push_str(&format!("\n{}\n", task.description.trim()));
        }
        if !task.acceptance_criteria.is_empty() {
            core.push_str("\n验收标准:\n");
            for item in &task.acceptance_criteria {
                core.push_str(&format!("- {item}\n"));
            }
        }
        if let Some(reason) = &task.block_reason {
            core.push_str(&format!("\n阻塞原因: {reason}\n"));
        }
    } else {
        core.push_str(&format!("## 项目上下文 · {}\n\n", actor.name));
        let mine = my_open_tasks(conn, actor)?;
        if mine.is_empty() {
            core.push_str("当前没有负责中的任务。\n");
        } else {
            core.push_str("负责中的任务:\n");
            for task in &mine {
                core.push_str(&format!("- {} [{}] {}\n", task.code, task.status, task.title));
            }
        }
    }
    sections.push(Section { name: "任务描述与验收标准", drop_rank: 0, body: core });

    // 依赖
    let dep_body = match &focus {
        Some(task) => {
            let list = deps::of_task(conn, &task.id)?;
            if list.is_empty() {
                String::new()
            } else {
                let mut s = String::from("## 依赖\n\n");
                for d in &list {
                    s.push_str(&format!(
                        "- {} [{}] {} ({})\n",
                        d.depends_on_code, d.dependency_type, d.depends_on_title, d.depends_on_status
                    ));
                }
                s
            }
        }
        None => String::new(),
    };
    sections.push(Section { name: "依赖", drop_rank: 2, body: dep_body });

    // 决策
    let decisions: Vec<Decision> = decisions::list(conn, Some("accepted"), None)?;
    let dec_body = if decisions.is_empty() {
        String::new()
    } else {
        let mut s = String::from("## 已定决策\n\n");
        for d in decisions.iter().take(5) {
            s.push_str(&format!(
                "- {} {}（{}）\n",
                d.code.clone().unwrap_or_default(),
                d.title,
                d.scope
            ));
        }
        s
    };
    sections.push(Section { name: "决策", drop_rank: 1, body: dec_body });

    // 相关消息
    let msgs = messages::list(conn, actor, false, focus.as_ref().map(|t| t.code.as_str()))?;
    let msg_body = if msgs.is_empty() {
        String::new()
    } else {
        let mut s = String::from("## 相关消息\n\n");
        for m in msgs.iter().take(6) {
            s.push_str(&format!(
                "- {} {} → {}: {} [{}]\n",
                m.code,
                m.from_name.clone().unwrap_or_default(),
                m.to_name.clone().unwrap_or_default(),
                m.subject,
                m.status
            ));
            if !m.body.trim().is_empty() {
                s.push_str(&format!("  {}\n", m.body.trim().replace('\n', " ")));
            }
        }
        s
    };
    sections.push(Section { name: "相关消息", drop_rank: 3, body: msg_body });

    // 事件摘要
    let ev_body = match &focus {
        Some(task) => {
            let mut stmt = conn.prepare(
                "SELECT type, created_at FROM events WHERE entity_id = ?1 ORDER BY id DESC LIMIT 8",
            )?;
            let rows = stmt
                .query_map(params![task.id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                String::new()
            } else {
                let mut s = String::from("## 事件摘要\n\n");
                for (kind, ts) in rows {
                    s.push_str(&format!("- {kind} · {}\n", ago(ts)));
                }
                s
            }
        }
        None => String::new(),
    };
    sections.push(Section { name: "事件摘要", drop_rank: 4, body: ev_body });

    sections.retain(|s| !s.body.is_empty());

    let mut dropped: Vec<String> = Vec::new();
    let mut truncated = false;
    if let Some(limit) = limit {
        loop {
            let total: usize = sections.iter().map(|s| estimate_tokens(&s.body)).sum();
            if total <= limit {
                break;
            }
            let victim = sections
                .iter()
                .filter(|s| s.drop_rank > 0)
                .max_by_key(|s| s.drop_rank)
                .map(|s| s.drop_rank);
            match victim {
                Some(rank) => {
                    let index = sections.iter().position(|s| s.drop_rank == rank);
                    if let Some(i) = index {
                        dropped.push(sections[i].name.to_string());
                        sections.remove(i);
                    }
                    truncated = true;
                }
                None => {
                    // 只剩不可裁剪的部分，超就超，但不假装没超
                    truncated = true;
                    break;
                }
            }
        }
    }

    let mut text = String::new();
    for section in &sections {
        text.push_str(&section.body);
        if !text.ends_with("\n\n") {
            text.push('\n');
        }
    }
    if !dropped.is_empty() {
        text.push_str(&format!("\n> 因预算丢弃: {}\n", dropped.join(", ")));
    }

    let used = estimate_tokens(&text);
    Ok((text, Budget { limit, used, truncated, dropped }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrate::migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO agents (id, name, role, capabilities, status, token_hash, last_seen_at, created_at)
             VALUES ('a1', '甲', 'backend', '[]', 'idle', 'h1', 0, 0),
                    ('a2', '乙', 'reviewer', '[]', 'idle', 'h2', 0, 0)",
            [],
        )
        .unwrap();
        conn
    }

    fn agent(conn: &Connection, id: &str) -> Agent {
        crate::agents::find_by_id(conn, id).unwrap().unwrap()
    }

    /// 插一条消息。`root` 为 None 表示它是线程根。
    fn msg(
        conn: &Connection,
        id: &str,
        code: &str,
        from: &str,
        to: &str,
        msg_type: &str,
        created_at: i64,
        root: Option<&str>,
    ) {
        let root = root.unwrap_or(id);
        conn.execute(
            "INSERT INTO messages (id, code, from_agent, to_agent, type, subject, body, status,
                                   created_at, root_id)
             VALUES (?1, ?2, ?3, ?4, ?5, 's', 'b', 'pending', ?6, ?7)",
            params![id, code, from, to, msg_type, created_at, root],
        )
        .unwrap();
    }

    #[test]
    fn debt_ranks_owed_first_then_oldest() {
        let conn = db();
        // 乙 欠 甲 的两条提问：一条早、一条晚
        msg(&conn, "m1", "MSG-001", "a2", "a1", "request", 1_000, None);
        msg(&conn, "m2", "MSG-002", "a2", "a1", "question", 2_000, None);
        // 甲 也欠 乙 一条
        msg(&conn, "m3", "MSG-003", "a1", "a2", "review", 1_500, None);

        let mine = open_threads(&conn, &agent(&conn, "a1")).unwrap();
        assert_eq!(mine.len(), 3);
        assert_eq!(mine[0].reply_to, "MSG-001", "欠得最久的排最前面");
        assert_eq!(mine[1].reply_to, "MSG-002");
        assert!(mine[0].is_owed() && mine[1].is_owed());
        assert_eq!(mine[2].reply_to, "MSG-003", "自己发出去的排最后");
        assert!(!mine[2].is_owed());
        assert_eq!(mine[2].peer, "乙");
    }

    #[test]
    fn response_is_not_a_debt() {
        let conn = db();
        msg(&conn, "m1", "MSG-001", "a2", "a1", "request", 1_000, None);
        // 甲 回的是一句话（response），不是新问题 —— 这条线该静下来
        msg(&conn, "m2", "MSG-002", "a1", "a2", "response", 2_000, Some("m1"));

        assert!(open_threads(&conn, &agent(&conn, "a1")).unwrap().is_empty());
        assert!(open_threads(&conn, &agent(&conn, "a2")).unwrap().is_empty());
    }

    #[test]
    fn closed_thread_stops_owing() {
        let conn = db();
        msg(&conn, "m1", "MSG-001", "a2", "a1", "request", 1_000, None);
        conn.execute("UPDATE messages SET status = 'closed', closed_at = 1", []).unwrap();

        assert!(open_threads(&conn, &agent(&conn, "a1")).unwrap().is_empty());
    }

    #[test]
    fn mutual_wait_lists_the_peer_once() {
        let conn = db();
        msg(&conn, "m1", "MSG-001", "a2", "a1", "request", 1_000, None);
        msg(&conn, "m2", "MSG-002", "a1", "a2", "request", 2_000, None);

        let threads = open_threads(&conn, &agent(&conn, "a1")).unwrap();
        assert_eq!(mutual_waits(&threads), vec!["乙".to_string()]);
    }

    #[test]
    fn notification_type_never_owes() {
        let conn = db();
        msg(&conn, "m1", "MSG-001", "a2", "a1", "notification", 1_000, None);
        assert!(open_threads(&conn, &agent(&conn, "a1")).unwrap().is_empty());
    }
}