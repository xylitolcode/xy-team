//! 临时需求备注（note）。
//!
//! 用户常常在 Agent 干活时顺口补一句：“顺便把那个也改一下”。
//! 这句话如果只落在聊天记录里，等于没说过——用户以为交代了，Agent 以为没听见，
//! 一周后翻记录才发现两边都没错，只是没人记。
//!
//! note 就是这个落点：挂在卡上、不改状态、不进依赖图、不占 WIP 额度。
//! 它等着被定性——追加到这张卡（append）/ 另开一张（newtask）/ 不用管（ignore）。
//! 定性是主理人的活，Agent 只负责记下来。

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

use crate::agents::Agent;
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::tasks;
use crate::util::now_ts;

/// 备注上限。它是"一句话"，不是需求文档；
/// 写不下的说明用户其实提了一个新任务，该走 create。
pub const NOTE_MAX_CHARS: usize = 200;

pub const VERDICTS: &[&str] = &["append", "newtask", "ignore"];

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub id: String,
    /// 短码，列表里用它引用
    pub short: String,
    pub task_id: String,
    pub task_code: String,
    pub task_title: String,
    pub body: String,
    pub status: String,
    pub verdict: Option<String>,
    pub verdict_note: Option<String>,
    pub author_name: Option<String>,
    pub triaged_by_name: Option<String>,
    pub created_at: i64,
    pub triaged_at: Option<i64>,
}

const SELECT: &str = "SELECT n.id, n.task_id, t.code, t.title, n.body, n.status, n.verdict,
                             n.verdict_note,
                             (SELECT name FROM agents WHERE agents.id = n.agent_id),
                             (SELECT name FROM agents WHERE agents.id = n.triaged_by),
                             n.created_at, n.triaged_at
                        FROM notes n JOIN tasks t ON t.id = n.task_id";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Note> {
    let id: String = row.get(0)?;
    let short = id.chars().take(6).collect::<String>();
    Ok(Note {
        short,
        id,
        task_id: row.get(1)?,
        task_code: row.get(2)?,
        task_title: row.get(3)?,
        body: row.get(4)?,
        status: row.get(5)?,
        verdict: row.get(6)?,
        verdict_note: row.get(7)?,
        author_name: row.get(8)?,
        triaged_by_name: row.get(9)?,
        created_at: row.get(10)?,
        triaged_at: row.get(11)?,
    })
}

pub fn add(conn: &mut Connection, actor: &Agent, reference: &str, body: &str) -> Result<Note> {
    let body = body.trim();
    if body.is_empty() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "备注正文不能为空：这条要能读懂，不然定性时还得回来问你",
        ));
    }
    if body.chars().count() > NOTE_MAX_CHARS {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!(
                "备注 {} 字，超过上限 {NOTE_MAX_CHARS}。写成一句能读懂的要求；\
                 这是一件新活的话，直接开卡更合适",
                body.chars().count()
            ),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = tasks::get(&tx, reference)?;
    let now = now_ts();
    let id = uuid::Uuid::new_v4().to_string();

    tx.execute(
        "INSERT INTO notes (id, task_id, agent_id, body, status, created_at)
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5)",
        params![id, task.id, actor.id, body, now],
    )?;

    let event_id = events::append(
        &tx,
        "NOTE_ADDED",
        &actor.id,
        "task",
        &task.id,
        json!({"code": task.code, "note": id, "body": body}),
    )?;

    // 通知主理人与创建者：备注不催人，但得让该定性的人知道有东西待定性
    let mut recipients = vec![task.created_by.clone()];
    if let Some(steward) = crate::steward::steward_id(&tx)? {
        recipients.push(steward);
    }
    recipients.retain(|r| r != &actor.id);
    recipients.sort();
    recipients.dedup();
    events::notify(&tx, event_id, &recipients)?;

    let note = get(&tx, &id)?;
    tx.commit()?;
    Ok(note)
}

fn get(conn: &Connection, id: &str) -> Result<Note> {
    conn.query_row(&format!("{SELECT} WHERE n.id = ?1"), params![id], from_row)
        .optional()?
        .ok_or_else(|| AppError::new(ErrorCode::TaskNotFound, format!("备注 {id} 不存在")))
}

pub fn list(conn: &Connection, status: &str, task: Option<&str>) -> Result<Vec<Note>> {
    let want_all = status.eq_ignore_ascii_case("all");
    let mut sql = format!("{SELECT} WHERE 1 = 1");
    let mut args: Vec<String> = Vec::new();

    if !want_all {
        sql.push_str(" AND n.status = ?");
        args.push(status.to_string());
    }
    if let Some(reference) = task {
        let t = tasks::get(conn, reference)?;
        sql.push_str(" AND n.task_id = ?");
        args.push(t.id);
    }
    sql.push_str(" ORDER BY n.created_at");

    let mut stmt = conn.prepare(&sql)?;
    let params: Vec<&dyn rusqlite::ToSql> =
        args.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
    let rows = stmt
        .query_map(params.as_slice(), from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// 定性：备注不是任务，得有人把它翻译成动作。
/// 这里只写结论，真正的动作（append / create）仍由人显式执行——
/// 备注的一句话通常不足以直接当 --what 用。
pub fn triage(
    conn: &mut Connection,
    actor: &Agent,
    reference: &str,
    verdict: &str,
    note: &str,
) -> Result<Note> {
    if !VERDICTS.contains(&verdict) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("定性必须是 {} 之一，收到 {verdict}", VERDICTS.join(" / ")),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !(crate::steward::is_steward(&tx, actor)? || crate::steward::is_human(actor)) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "备注定性是编排动作：由项目主理人或 human 来判",
        ));
    }

    let found = resolve(&tx, reference)?;
    if found.status != "pending" {
        return Err(AppError::new(
            ErrorCode::MessageStateInvalid,
            format!("备注 #{} 已经定性为 {}，不用再判一次", found.short, found.verdict.unwrap_or_default()),
        ));
    }

    let now = now_ts();
    tx.execute(
        "UPDATE notes SET status='triaged', verdict=?1, verdict_note=?2, triaged_by=?3, triaged_at=?4
          WHERE id=?5",
        params![verdict, note.trim(), actor.id, now, found.id],
    )?;

    events::append(
        &tx,
        "NOTE_TRIAGED",
        &actor.id,
        "task",
        &found.task_id,
        json!({
            "code": found.task_code,
            "note": found.short,
            "body": found.body,
            "verdict": verdict,
            "note_text": note.trim(),
        }),
    )?;

    let updated = get(&tx, &found.id)?;
    tx.commit()?;
    Ok(updated)
}

/// 接受完整 id 或短码前缀
fn resolve(conn: &Connection, reference: &str) -> Result<Note> {
    let reference = reference.trim_start_matches('#');
    conn.query_row(
        &format!("{SELECT} WHERE n.id = ?1 OR n.id LIKE ?2"),
        params![reference, format!("{reference}%")],
        from_row,
    )
    .optional()?
    .ok_or_else(|| AppError::new(ErrorCode::TaskNotFound, format!("找不到备注 {reference}")))
}
