//! 工作模式：项目级的一个开关，默认 `auto`。
//!
//! **它是软约束。** 只影响两件事：默认值（新任务的审核方式）和提示文案，
//! 不阻止任何命令。用户随时可以在 solo 的项目里再拉一个 Agent 进来——
//! 硬校验会在那一刻把正常协作卡死，而模式描述的是「现在大概怎么用」，
//! 不是门禁。

use crate::agents::Agent;
use crate::error::{AppError, ErrorCode, Result};
use crate::util::{ago, now_ts};
use rusqlite::{params, Connection};
use serde::Serialize;

/// 活跃判定窗口，和 `offline` 的推导阈值一致（900 秒）
const ACTIVE_WINDOW_SECS: i64 = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Auto,
    Concurrent,
    Sequential,
    Solo,
}

impl Mode {
    pub fn parse(raw: &str) -> Result<Mode> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Mode::Auto),
            "concurrent" | "并发" => Ok(Mode::Concurrent),
            "sequential" | "serial" | "接力" => Ok(Mode::Sequential),
            "solo" | "单人" => Ok(Mode::Solo),
            other => Err(AppError::new(
                ErrorCode::Usage,
                format!("模式必须是 auto / concurrent / sequential / solo 之一，收到 {other}"),
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Concurrent => "concurrent",
            Mode::Sequential => "sequential",
            Mode::Solo => "solo",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Mode::Auto => "自动",
            Mode::Concurrent => "并发",
            Mode::Sequential => "接力",
            Mode::Solo => "单人",
        }
    }

    /// 新任务的审核方式默认值：单人模式下没人替你验，别把卡挂在 submitted 上等
    pub fn review_default(&self) -> &'static str {
        match self {
            Mode::Solo => "self",
            _ => "cross",
        }
    }
}

/// 现算出来的判断，附带依据。依据是给人看的，也是给 Agent 抄进回复的。
#[derive(Debug, Clone)]
pub struct Detection {
    pub mode: Mode,
    pub evidence: Vec<String>,
}

/// 看谁在动、谁手上有卡、有没有留给我的交接。
pub fn detect(conn: &Connection, me: Option<&str>) -> Result<Detection> {
    let me = me.unwrap_or("");
    let since = now_ts() - ACTIVE_WINDOW_SECS;
    let mut evidence = Vec::new();

    // 「还在动」只算在岗的人。下班的人 last_seen 可能刚刚刷新（他跑 team off
    // 本身就会 touch），拿它当活跃证据会让模式永远判成并发。
    let mut stmt = conn.prepare(
        "SELECT name, last_seen_at FROM agents
         WHERE id != ?1 AND last_seen_at > ?2 AND off_duty_at IS NULL
         ORDER BY last_seen_at DESC LIMIT 3",
    )?;
    let rows = stmt.query_map(params![me, since], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (name, seen) = row?;
        evidence.push(format!("{name} {}还在动", ago(seen)));
    }

    // 卡不算「活跃」，但算「有人占着文件」：下班的人手上没交的卡仍然按并发处理，
    // 因为那些文件可能停在半路。证据里标出来，好让 Agent 先看交接再动手。
    let mut stmt = conn.prepare(
        "SELECT t.code, t.status,
                COALESCE(a.name, t.assignee, '?') AS owner,
                a.off_duty_at
         FROM tasks t LEFT JOIN agents a ON a.id = t.assignee
         WHERE t.status IN ('claimed', 'in_progress')
           AND t.assignee IS NOT ?1
         ORDER BY t.updated_at DESC LIMIT 3",
    )?;
    let rows = stmt.query_map(params![me], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
        ))
    })?;
    for row in rows {
        let (code, status, owner, off_duty_at) = row?;
        let doing = if status == "in_progress" { "进行中" } else { "已认领" };
        let note = if off_duty_at.is_some() { "（已下班，卡没交）" } else { "" };
        evidence.push(format!("{code} 由 {owner} {doing}{note}"));
    }

    // 有人在动，或者别人手上握着没交的卡：按并发走，最安全
    let has_others = !evidence.is_empty();

    // 没有别人在动，但桌上有留给我的交接：这是接力，不是单人
    let handoff: Option<String> = conn
        .query_row(
            "SELECT code FROM messages
             WHERE to_agent = ?1 AND type = 'handoff' AND status = 'pending'
             ORDER BY created_at DESC LIMIT 1",
            params![me],
            |r| r.get(0),
        )
        .ok();
    if let Some(code) = &handoff {
        evidence.push(format!("{code} 是一条待处理的交接"));
    }

    let mode = if has_others {
        Mode::Concurrent
    } else if handoff.is_some() {
        Mode::Sequential
    } else {
        Mode::Solo
    };
    Ok(Detection { mode, evidence })
}

pub fn stored(conn: &Connection) -> Result<Mode> {
    let raw: String = conn.query_row(
        "SELECT mode FROM projects ORDER BY rowid DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    Ok(Mode::parse(&raw).unwrap_or(Mode::Auto))
}

/// 生效模式 = 锁定的值；锁的是 auto 就现算。
pub fn effective(conn: &Connection, me: Option<&str>) -> Result<(Mode, Mode, Detection)> {
    let locked = stored(conn)?;
    let detection = detect(conn, me)?;
    let effective = if locked == Mode::Auto { detection.mode } else { locked };
    Ok((effective, locked, detection))
}

/// 软约束的自检：模式和观测对不上时给一句提示，**不拒绝**。
/// 只在「锁了 solo 却还有别人在动」这一种情况下说话——这是真会踩到人的场景，
/// 其他组合提示了也只是噪音。
pub fn mismatch_hint(locked: Mode, detection: &Detection) -> Option<String> {
    if locked == Mode::Solo && detection.mode == Mode::Concurrent {
        return Some(format!(
            "⚠ 模式锁的是 solo，但 {}。不拦你，要按并发走就 team mode set concurrent",
            detection.evidence.join("；")
        ));
    }
    None
}

/// 改模式：任何有身份的 Agent 都能改，变更进事件流，谁改的一眼可见。
pub fn set(conn: &mut Connection, actor: &Agent, mode: Mode, reason: &str) -> Result<(Mode, i64)> {
    let previous = stored(conn)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE projects SET mode = ?1 WHERE rowid = (SELECT MAX(rowid) FROM projects)",
        params![mode.as_str()],
    )?;
    let event_id = crate::events::append(
        &tx,
        "PROJECT_MODE_CHANGED",
        &actor.id,
        "project",
        "",
        serde_json::json!({
            "from": previous.as_str(),
            "to": mode.as_str(),
            "reason": reason,
        }),
    )?;
    tx.commit()?;
    Ok((previous, event_id))
}

/// `team mode` 的文本输出
pub fn describe(effective: Mode, locked: Mode, detection: &Detection) -> String {
    let source = if locked == Mode::Auto { "现算".to_string() } else { "锁定".to_string() };
    let mut out = format!(
        "模式: {}（{}，{}）\n生效: {}（{}）\n",
        locked.as_str(),
        locked.label(),
        source,
        effective.as_str(),
        effective.label()
    );
    if detection.evidence.is_empty() {
        out.push_str("判据: 这会儿没有别人在动，也没有待处理的交接\n");
    } else {
        out.push_str(&format!("判据: {}\n", detection.evidence.join("；")));
    }
    out.push_str(&format!(
        "影响: 新任务默认 --review {}；不阻止任何命令，随时可以再加 Agent\n",
        effective.review_default()
    ));
    if let Some(hint) = mismatch_hint(locked, detection) {
        out.push_str(&format!("\n{hint}\n"));
    }
    out
}
