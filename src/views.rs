use crate::agents::Agent;
use crate::decisions::{self, Decision};
use crate::deps;
use crate::error::Result;
use crate::messages::{self, Message};
use crate::tasks::{self, Task};
use crate::util::ago;
use rusqlite::{params, Connection};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Inbox {
    pub current_tasks: Vec<Task>,
    pub participating_tasks: Vec<Task>,
    pub pending_messages: Vec<Message>,
    pub notifications: Vec<Notice>,
    pub blocked: Vec<Task>,
    pub recent_events: Vec<Notice>,
    /// 还没填的坑，全员共享，顺手带进收件箱
    pub open_pits: Vec<crate::pits::Pit>,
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
    let mut stmt = conn.prepare(
        "SELECT e.id, e.type, e.entity_id, e.created_at
         FROM notifications n JOIN events e ON e.id = n.event_id
         WHERE n.recipient = ?1
         ORDER BY e.id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![actor.id, limit], |row| {
        let event_type: String = row.get(1)?;
        Ok(Notice {
            event_id: row.get(0)?,
            summary: format!("{event_type} · {}", ago(row.get::<_, i64>(3)?)),
            event_type,
            entity_id: row.get(2)?,
            created_at: row.get(3)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn inbox(conn: &Connection, actor: &Agent) -> Result<Inbox> {
    let current_tasks = my_open_tasks(conn, actor)?;
    // 参与但不由我负责的任务：别和"我的活"混在一起
    let participating_tasks: Vec<Task> = tasks::participating(conn, actor)?
        .into_iter()
        .filter(|t| t.assignee.as_deref() != Some(actor.id.as_str()))
        .collect();
    let pending_messages = messages::list(conn, actor, true, None)?;
    let blocked = current_tasks.iter().filter(|t| t.status == "blocked").cloned().collect();
    let all = notices(conn, actor, 10)?;
    let unhandled: Vec<Notice> = {
        let mut out = Vec::new();
        for notice in &all {
            let handled: bool = conn
                .query_row(
                    "SELECT status FROM notifications WHERE event_id = ?1 AND recipient = ?2",
                    params![notice.event_id, actor.id],
                    |r| r.get::<_, String>(0),
                )
                .map(|s| s != "pending")
                .unwrap_or(false);
            if !handled {
                out.push(notice.clone());
            }
        }
        out
    };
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

    for msg in messages::list(conn, actor, true, None)?.into_iter().filter(|m| {
        m.msg_type == "request" || m.msg_type == "question" || m.msg_type == "blocker"
    }) {
        out.push(Suggestion {
            kind_of: "reply".into(),
            label: format!("回复 {}", msg.code),
            detail: format!("来自 {}：{}", msg.from_name.unwrap_or_default(), msg.subject),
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