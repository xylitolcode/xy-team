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

/// 审查结论：机器可读，别再让对端去 body 里猜「过了没有」
pub const VERDICTS: &[&str] = &["approved", "changes_requested", "comment"];

fn check_verdict(verdict: Option<&str>) -> Result<Option<String>> {
    match verdict {
        None | Some("") => Ok(None),
        Some(value) => {
            let value = value.trim();
            if VERDICTS.contains(&value) {
                Ok(Some(value.to_string()))
            } else {
                Err(AppError::new(
                    ErrorCode::Usage,
                    format!("结论必须是 {} 之一", VERDICTS.join(" / ")),
                ))
            }
        }
    }
}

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
    /// approved / changes_requested / comment；不带结论的消息为 null
    pub verdict: Option<String>,
    pub parent_id: Option<String>,
    /// 线程根。一问一答归到同一条，收件箱才不用把一件事拆成十三条念
    pub root_id: Option<String>,
    /// 发问时声明的「我要你回什么」，一句话。不期待回复的消息为 null
    pub expects: Option<String>,
    /// 真正结案的时刻。null = 还没结案（欠条/等待都靠它判定）
    pub closed_at: Option<i64>,
    /// 明确拒绝的原因。沉默是最坏的沟通状态，拒绝要比沉默便宜
    pub decline_reason: Option<String>,
    pub created_at: i64,
    pub replied_at: Option<i64>,
}

const COLS: &str = "m.id, m.code, m.from_agent,
                    (SELECT name FROM agents WHERE agents.id = m.from_agent) AS from_name,
                    m.to_agent,
                    (SELECT name FROM agents WHERE agents.id = m.to_agent) AS to_name,
                    m.task_id,
                    (SELECT code FROM tasks WHERE tasks.id = m.task_id) AS task_code,
                    m.type, m.subject, m.body, m.status, m.parent_id, m.created_at, m.replied_at,
                    m.verdict, m.root_id, m.expects, m.closed_at, m.decline_reason";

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
        verdict: row.get(15)?,
        root_id: row.get(16)?,
        expects: row.get(17)?,
        closed_at: row.get(18)?,
        decline_reason: row.get(19)?,
    })
}

pub fn get(conn: &Connection, reference: &str) -> Result<Message> {
    let sql = format!("SELECT {COLS} FROM messages m WHERE m.code = ?1 OR m.id = ?1");
    conn.query_row(&sql, params![reference], from_row)
        .optional()?
        .ok_or_else(|| AppError::new(ErrorCode::MessageNotFound, format!("消息 {reference} 不存在")))
}

/// 会产生欠条、需要收件人回应的消息类型。
pub fn needs_reply(msg_type: &str) -> bool {
    matches!(msg_type, "request" | "question" | "blocker" | "review" | "handoff")
}

/// 任务相关人：负责人、创建者、参与者、主理人、human。
///
/// 挂在 task 下的消息视为任务讨论，这些人可看正文、可看整段对话；不在其中的人
/// 仍按私信处理。
pub fn task_related(conn: &Connection, actor: &Agent, task_id: &str) -> Result<bool> {
    if crate::steward::is_human(actor) {
        return Ok(true);
    }
    if crate::steward::steward_id(conn)?.as_deref() == Some(actor.id.as_str()) {
        return Ok(true);
    }
    let row: Option<(Option<String>, String)> = conn
        .query_row(
            "SELECT assignee, created_by FROM tasks WHERE id = ?1",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((assignee, created_by)) = row else {
        return Ok(false);
    };
    if assignee.as_deref() == Some(actor.id.as_str()) || created_by == actor.id {
        return Ok(true);
    }
    let joined: i64 = conn.query_row(
        "SELECT COUNT(*) FROM task_participants WHERE task_id = ?1 AND agent_id = ?2",
        params![task_id, actor.id],
        |r| r.get(0),
    )?;
    Ok(joined > 0)
}

/// 这条消息挂在任务下、且 actor 是该任务的局内人 → 可看正文。
pub fn can_view_task_chat(conn: &Connection, actor: &Agent, msg: &Message) -> Result<bool> {
    match &msg.task_id {
        Some(task_id) => task_related(conn, actor, task_id),
        None => Ok(false),
    }
}

/// 某个任务下的全部消息（任务讨论），按时间正序，最多 limit 条（取最近的）。
pub fn for_task(conn: &Connection, task_id: &str, limit: i64) -> Result<Vec<Message>> {
    let sql = format!(
        "SELECT {COLS} FROM messages m WHERE m.task_id = ?1
         ORDER BY m.created_at DESC, m.code DESC LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt
        .query_map(params![task_id, limit], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    Ok(rows)
}

pub fn list(
    conn: &Connection,
    actor: &Agent,
    unread_only: bool,
    task_ref: Option<&str>,
) -> Result<Vec<Message>> {
    let task_id: Option<String> = match task_ref {
        Some(reference) => conn
            .query_row(
                "SELECT id FROM tasks WHERE code = ?1 OR id = ?1",
                params![reference],
                |row| row.get(0),
            )
            .optional()?,
        None => None,
    };
    if task_ref.is_some() && task_id.is_none() {
        return Ok(Vec::new());
    }
    // 任务讨论：任务相关人看这张卡下的整段对话；其他人仍只看自己收发的。
    // 未读是我的个人账，不因为“能看到整段”就变成全房间未读。
    let room = match (&task_id, unread_only) {
        (Some(id), false) => task_related(conn, actor, id)?,
        _ => false,
    };

    let mut sql = format!("SELECT {COLS} FROM messages m WHERE ");
    let mut binds: Vec<String> = Vec::new();
    if room {
        sql.push_str("m.task_id = ?");
        binds.push(task_id.unwrap_or_default());
    } else {
        sql.push_str("(m.to_agent = ? OR m.from_agent = ?)");
        binds.push(actor.id.clone());
        binds.push(actor.id.clone());
        if unread_only {
            sql.push_str(" AND m.to_agent = ? AND m.status = 'pending'");
            binds.push(actor.id.clone());
        }
        if let Some(id) = &task_id {
            sql.push_str(" AND m.task_id = ?");
            binds.push(id.clone());
        }
    }
    sql.push_str(" ORDER BY m.created_at DESC, m.code DESC");

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(binds.iter()), from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// 全项目的消息，不按身份过滤。**只读**，给 TUI 的人类视角用。
///
/// `list` 是「我的收件箱」，必须知道 actor 是谁；TUI 不带身份（带了就会
/// `agents::touch` 写 last_seen，把一个纯观察者变成活跃参与者），所以单独开一个口。
pub fn list_all(conn: &Connection, limit: i64) -> Result<Vec<Message>> {
    let sql = format!("SELECT {COLS} FROM messages m ORDER BY m.created_at DESC, m.code DESC LIMIT ?1");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit], from_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn next_code(conn: &Connection) -> Result<String> {
    conn.execute("UPDATE counters SET value = value + 1 WHERE name = 'message'", [])?;
    let value: i64 =
        conn.query_row("SELECT value FROM counters WHERE name = 'message'", [], |r| r.get(0))?;
    Ok(format!("MSG-{value:03}"))
}

pub struct SendOutcome {
    pub message: Message,
    /// 寻址/在岗情况的补充说明，给发件人看
    pub note: Option<String>,
}

/// 寻址：`名字` / `role:xxx` / `cap:xxx`
///
/// 名字是精确的；`role:` / `cap:` 是「谁现在能干这个活」，由系统解析到当下在岗的人。
/// 这样 A 不必知道 B 的名字，也不必知道 B 是否下班了 —— 这正是减少用户传话的关键。
///
/// 多个候选人时不报错、直接选一个并说明还有谁：报错会把 A 打回「问用户该发给谁」，
/// 那正是我们要消灭的那次传话。
fn resolve_recipient(
    conn: &Connection,
    actor: &Agent,
    spec: &str,
) -> Result<(String, Option<String>)> {
    let spec = spec.trim();
    let (mode, needle) = if let Some(rest) = spec.strip_prefix("role:") {
        ("role", rest.trim())
    } else if let Some(rest) = spec.strip_prefix("cap:") {
        ("cap", rest.trim())
    } else {
        let recipient = agents::find_by_name(conn, spec)?.ok_or_else(|| {
            AppError::new(ErrorCode::AgentNotFound, format!("Agent {spec} 不存在"))
        })?;
        return Ok((recipient.id, None));
    };

    if needle.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("寻址 {spec} 缺少值，写成 role:reviewer 或 cap:rust"),
        ));
    }

    let all = agents::list(conn)?;
    let now = now_ts();
    let mut hits: Vec<(usize, i64, String, String)> = Vec::new();
    for agent in all.iter().filter(|a| a.id != actor.id) {
        let matched = match mode {
            "role" => agent.role.as_deref() == Some(needle),
            _ => agent.capabilities.contains(&format!("\"{needle}\"")),
        };
        if !matched || agent.is_off_duty() {
            continue;
        }
        // 排序键：0 = 最近露过面，1 = 没动静；同档里挑手上活少的
        let stale = if now - agent.last_seen_at > crate::agents::OFFLINE_AFTER_SECS {
            1
        } else {
            0
        };
        let open: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tasks WHERE assignee = ?1
                   AND status IN ('claimed', 'in_progress', 'reviewing', 'blocked')",
                params![agent.id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        hits.push((stale, open, agent.id.clone(), agent.name.clone()));
    }

    if hits.is_empty() {
        let on_duty: Vec<String> = all
            .iter()
            .filter(|a| !a.is_off_duty())
            .filter(|a| a.id != actor.id)
            .map(|a| match &a.role {
                Some(role) => format!("{}（{role}）", a.name),
                None => a.name.clone(),
            })
            .collect();
        let roster = if on_duty.is_empty() {
            "当下没有其他在岗 Agent".to_string()
        } else {
            format!("当下在岗：{}", on_duty.join("、"))
        };
        return Err(AppError::new(
            ErrorCode::AgentNotFound,
            format!("{spec} 没有匹配的在岗 Agent，消息没有发出（{roster}）"),
        ));
    }

    hits.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    let (stale, _, id, name) = hits[0].clone();
    let mut note = if stale == 1 {
        Some(format!("{name} 最近没动静（超过 {} 分钟没调用命令），消息会留着等他上线", crate::agents::OFFLINE_AFTER_SECS / 60))
    } else {
        None
    };
    if hits.len() > 1 {
        let others: Vec<&str> = hits[1..].iter().map(|h| h.3.as_str()).collect();
        let extra = format!("{spec} 匹配到 {} 人，发给了 {name}（还有 {}）", hits.len(), others.join("、"));
        note = Some(match note {
            Some(prev) => format!("{prev}；{extra}"),
            None => extra,
        });
    }
    Ok((id, note))
}

pub fn send(
    conn: &mut Connection,
    actor: &Agent,
    to_name: &str,
    msg_type: &str,
    task_ref: Option<&str>,
    subject: &str,
    body: &str,
    verdict: Option<&str>,
    expects: Option<&str>,
) -> Result<SendOutcome> {
    if !TYPES.contains(&msg_type) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("消息类型必须是 {} 之一", TYPES.join(" / ")),
        ));
    }
    let verdict = check_verdict(verdict)?;
    let expects = expects.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let (recipient_id, mut note) = resolve_recipient(&tx, actor, to_name)?;
    let recipient = agents::find_by_id(&tx, &recipient_id)?.ok_or_else(|| {
        AppError::new(ErrorCode::AgentNotFound, format!("Agent {to_name} 不存在"))
    })?;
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
        "INSERT INTO messages (id, code, from_agent, to_agent, task_id, type, subject, body, status,
                               created_at, verdict, expects, root_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9, ?10, ?11, ?1)",
        params![id, code, actor.id, recipient.id, task_id, msg_type, subject, body, now_ts(), verdict, expects],
    )?;

    let event_id = events::append(
        &tx,
        "MESSAGE_CREATED",
        &actor.id,
        "message",
        &id,
        json!({"code": code, "to": recipient.id, "type": msg_type, "subject": subject,
               "verdict": verdict, "expects": expects}),
    )?;
    events::notify(&tx, event_id, std::slice::from_ref(&recipient.id))?;

    // 不拦：消息是异步的，他上班后照样能读到。但得让发件人知道实情，
    // 免得发完就等一个不会响的人。
    if let Some(duty) = recipient.duty_note().filter(|_| recipient.is_off_duty()) {
        let line = format!("{}（{duty}），消息会留着，他上班后能看到", recipient.name);
        note = Some(match note {
            Some(prev) => format!("{prev}；{line}"),
            None => line,
        });
    }

    let message = get(&tx, &code)?;
    tx.commit()?;
    Ok(SendOutcome { message, note })
}

/// 回复一条消息。
///
/// 状态机在这儿必须收紧，否则会话状态和事实会分叉：
/// - `closed` / `resolved` 的会话不再接受回复，要接着说就新发一条（明确报错，别默默叠加）；
/// - 回复本身已经证明「我读过了」，原消息若是 `pending` 就顺带置为 `acknowledged`。
pub fn reply(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    body: &str,
    verdict: Option<&str>,
) -> Result<Message> {
    let verdict = check_verdict(verdict)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let original = get(&tx, reference)?;

    if original.from_agent != actor.id && original.to_agent != actor.id {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!("{} 不在 {} 的会话里", original.code, actor.name),
        ));
    }

    if matches!(original.status.as_str(), "closed" | "resolved") {
        return Err(AppError::new(
            ErrorCode::MessageStateInvalid,
            format!(
                "{} 已经是 {}，不能再回复；要接着说请新发一条消息",
                original.code, original.status
            ),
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
    // 线程根：原消息自己有根就跟着，没有就说明它是根
    let root_id = original.root_id.clone().or_else(|| Some(original.id.clone()));
    // 回复是「答复」不是「待办」：一出生就算已读，不再在对方账上留一条永远清不掉的未读。
    // 欠条本来就只认询问类消息，response 不产生欠条；未读清单也不该被答复刷屏。
    tx.execute(
        "INSERT INTO messages (id, code, from_agent, to_agent, task_id, type, subject, body, status,
                               parent_id, created_at, replied_at, verdict, root_id)
         VALUES (?1, ?2, ?3, ?4, ?5, 'response', ?6, ?7, 'acknowledged', ?8, ?9, ?10, ?11, ?12)",
        params![id, code, actor.id, target, original.task_id, original.subject, body,
                original.id, now, now, verdict, root_id],
    )?;
    // 回复即已读：原消息还挂着 pending 的话就地置为 acknowledged，别让「我回了它还显示未读」
    tx.execute(
        "UPDATE messages
            SET replied_at = ?1,
                status = CASE WHEN status = 'pending' THEN 'acknowledged' ELSE status END
          WHERE id = ?2",
        params![now, original.id],
    )?;

    let event_id = events::append(
        &tx,
        "MESSAGE_REPLIED",
        &actor.id,
        "message",
        &original.id,
        json!({"code": original.code, "reply_code": code, "verdict": verdict}),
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

/// 明确拒绝：不接这个活 / 不同意这个方案。
///
/// 沉默是最坏的沟通状态 —— 发件人分不清「没看到」「在忙」「不同意」，只好去问用户。
/// 所以必须给理由，且拒绝之后这条消息就算结案，不再挂在任何人的欠账里。
pub fn decline(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    reason: &str,
) -> Result<Message> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "拒绝必须写理由（--reason 一句话），否则对方分不清是不同意还是没看到",
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let message = get(&tx, reference)?;

    if message.to_agent != actor.id {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!("{} 是发给别人的，{} 不能替他拒绝", message.code, actor.name),
        ));
    }
    if message.closed_at.is_some() {
        return Err(AppError::new(
            ErrorCode::MessageStateInvalid,
            format!("{} 已经结案（{}），不能重复拒绝", message.code, message.status),
        ));
    }

    let now = now_ts();
    tx.execute(
        "UPDATE messages SET status = 'closed', closed_at = ?1, decline_reason = ?2 WHERE id = ?3",
        params![now, reason, message.id],
    )?;
    events::append(
        &tx,
        "MESSAGE_DECLINED",
        &actor.id,
        "message",
        &message.id,
        json!({"code": message.code, "reason": reason, "to": message.from_agent}),
    )?;

    let updated = get(&tx, &message.code)?;
    tx.commit()?;
    Ok(updated)
}

/// 结案：这事聊完了，别再挂着。会话双方都能关。
pub fn close(conn: &mut Connection, actor: &Agent, reference: &str) -> Result<Message> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let message = get(&tx, reference)?;

    if message.from_agent != actor.id && message.to_agent != actor.id {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            format!("{} 不在 {} 的会话里", message.code, actor.name),
        ));
    }
    if message.closed_at.is_some() {
        return Err(AppError::new(
            ErrorCode::MessageStateInvalid,
            format!("{} 已经结案（{}）", message.code, message.status),
        ));
    }

    let now = now_ts();
    tx.execute(
        "UPDATE messages SET status = 'closed', closed_at = ?1 WHERE id = ?2",
        params![now, message.id],
    )?;
    events::append(
        &tx,
        "MESSAGE_CLOSED",
        &actor.id,
        "message",
        &message.id,
        json!({"code": message.code}),
    )?;

    let updated = get(&tx, &message.code)?;
    tx.commit()?;
    Ok(updated)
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
        // 「我念过了」不等于「我办完了」：只推进已读，不给结案
        tx.execute(
            "UPDATE messages SET status = ?1, replied_at = COALESCE(replied_at, ?2) WHERE id = ?3",
            params![to_status, now, message.id],
        )?;
    } else {
        // 解决/关闭才写结案时间：这一列是「欠条」消失的依据
        tx.execute(
            "UPDATE messages SET status = ?1, closed_at = COALESCE(closed_at, ?2) WHERE id = ?3",
            params![to_status, now, message.id],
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
