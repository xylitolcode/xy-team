use crate::error::{AppError, ErrorCode, Result};
use crate::util::now_ts;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

/// 一个 Agent 身份由两件事共同描述：
/// - `name`：用户给它起的名字（“你叫老金，加入这个项目”），项目内唯一
/// - `platform`：它实际跑在哪个平台（doubao / claude-code / codex …），不唯一
///
/// 展示时写成 `老金 (doubao)`，机器读 JSON 时两个字段分开给。
/// `offline` 的推导阈值：超过这么久没执行过命令就当作离线。
/// 它是推导值，不是死亡判定——离线的 Agent 随时可能回来。
pub const OFFLINE_AFTER_SECS: i64 = 900;

#[derive(Debug, Clone, Serialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub platform: Option<String>,
    pub role: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    /// 下班时刻，NULL 表示在岗。与 `status` 正交：下班的人手上可能还有卡。
    pub off_duty_at: Option<i64>,
    /// 下班原因，一句话，给人看的
    pub off_duty_reason: Option<String>,
    /// 能力标签（JSON 数组原文）。寻址 `cap:xxx` 靠它
    pub capabilities: String,
}

impl Agent {
    /// 人类/终端里的一行身份：`老金 (doubao)`
    pub fn display(&self) -> String {
        display_identity(&self.name, self.platform.as_deref())
    }

    /// 是不是明确说了「下班」。这是意愿声明，不是离线推导。
    pub fn is_off_duty(&self) -> bool {
        self.off_duty_at.is_some()
    }

    /// 展示用状态。优先级是 **意愿 > 观测**：
    /// 说了下班就是 `off`，哪怕他 5 秒前刚跑过命令；没说下班才轮到
    /// `last_seen` 推导的 offline 和自报的 idle/working。
    pub fn status_label(&self, now: i64) -> &str {
        if self.is_off_duty() {
            "off"
        } else if now - self.last_seen_at > OFFLINE_AFTER_SECS {
            "offline"
        } else {
            self.status.as_str()
        }
    }

    /// 一行下班说明：`已下班 3h 前 · 今天收工`
    pub fn duty_note(&self) -> Option<String> {
        let since = self.off_duty_at?;
        let when = crate::util::ago(since);
        Some(match self.off_duty_reason.as_deref().map(str::trim) {
            Some(reason) if !reason.is_empty() => format!("已下班 {when} · {reason}"),
            _ => format!("已下班 {when}"),
        })
    }
}

/// 统一的身份拼装，任务负责人、参与者、消息收发都走这里
pub fn display_identity(name: &str, platform: Option<&str>) -> String {
    match platform.map(str::trim).filter(|p| !p.is_empty()) {
        Some(platform) => format!("{name} ({platform})"),
        None => name.to_string(),
    }
}

const SELECT_COLS: &str =
    "id, name, platform, role, status, created_at, last_seen_at, off_duty_at, off_duty_reason,
     capabilities";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    Ok(Agent {
        id: row.get(0)?,
        name: row.get(1)?,
        platform: row.get(2)?,
        role: row.get(3)?,
        status: row.get(4)?,
        created_at: row.get(5)?,
        last_seen_at: row.get(6)?,
        off_duty_at: row.get(7)?,
        off_duty_reason: row.get(8)?,
        capabilities: row.get(9)?,
    })
}

pub fn find_by_name(conn: &Connection, name: &str) -> Result<Option<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents WHERE name = ?1");
    Ok(conn.query_row(&sql, params![name], from_row).optional()?)
}

pub fn find_by_id(conn: &Connection, id: &str) -> Result<Option<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents WHERE id = ?1");
    Ok(conn.query_row(&sql, params![id], from_row).optional()?)
}

/// 按 token 哈希反查身份，`TEAM_TOKEN` 模式用
pub fn find_by_token(conn: &Connection, token_hash: &str) -> Result<Option<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents WHERE token_hash = ?1");
    Ok(conn.query_row(&sql, params![token_hash], from_row).optional()?)
}

pub fn list(conn: &Connection) -> Result<Vec<Agent>> {
    let sql = format!("SELECT {SELECT_COLS} FROM agents ORDER BY created_at, name");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn create(
    conn: &Connection,
    name: &str,
    platform: Option<&str>,
    role: Option<&str>,
    capabilities: &[String],
    token_hash: &str,
) -> Result<Agent> {
    let now = now_ts();
    let id = uuid::Uuid::new_v4().to_string();
    let caps = serde_json::to_string(capabilities).unwrap_or_else(|_| "[]".to_string());
    let platform = platform.map(str::trim).filter(|p| !p.is_empty());
    conn.execute(
        "INSERT INTO agents (id, name, platform, role, capabilities, status, token_hash, last_seen_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'idle', ?6, ?7, ?7)",
        params![id, name, platform, role, caps, token_hash, now],
    )?;
    find_by_id(conn, &id)?.ok_or_else(|| AppError::new(ErrorCode::Internal, "Agent 写入后读取失败"))
}

pub fn set_platform(conn: &Connection, agent_id: &str, platform: &str) -> Result<()> {
    conn.execute(
        "UPDATE agents SET platform = ?1 WHERE id = ?2",
        params![platform, agent_id],
    )?;
    Ok(())
}

pub fn set_token_hash(conn: &Connection, agent_id: &str, token_hash: &str) -> Result<()> {
    conn.execute(
        "UPDATE agents SET token_hash = ?1 WHERE id = ?2",
        params![token_hash, agent_id],
    )?;
    Ok(())
}

pub fn set_role(conn: &Connection, agent_id: &str, role: &str) -> Result<()> {
    conn.execute("UPDATE agents SET role = ?1 WHERE id = ?2", params![role, agent_id])?;
    Ok(())
}

/// 状态真变了才落库并写事件；同值重复设置不留噪音事件
pub fn set_status(conn: &Connection, agent_id: &str, status: &str) -> Result<()> {
    let current: Option<String> = conn
        .query_row("SELECT status FROM agents WHERE id = ?1", params![agent_id], |row| row.get(0))
        .optional()?;
    if current.as_deref() == Some(status) {
        return Ok(());
    }
    conn.execute("UPDATE agents SET status = ?1 WHERE id = ?2", params![status, agent_id])?;
    crate::events::append(
        conn,
        "AGENT_STATUS_CHANGED",
        agent_id,
        "agent",
        agent_id,
        serde_json::json!({ "from": current, "to": status }),
    )?;
    Ok(())
}

/// 每次命令执行刷新活跃时间；offline 由查询侧按阈值推导，不写库
pub fn touch(conn: &Connection, agent_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE agents SET last_seen_at = ?1 WHERE id = ?2",
        params![now_ts(), agent_id],
    )?;
    Ok(())
}

/// 下班：明确的意愿声明，别的 Agent 据此不再派活。
/// 返回 `(event_id, 下班时刻)`；本来就在下班状态时返回 `None`，不写重复事件。
pub fn set_off(conn: &Connection, agent: &Agent, reason: &str) -> Result<Option<(i64, i64)>> {
    if agent.is_off_duty() {
        return Ok(None);
    }
    let now = now_ts();
    let reason = reason.trim();
    conn.execute(
        "UPDATE agents SET off_duty_at = ?1, off_duty_reason = ?2 WHERE id = ?3",
        params![now, if reason.is_empty() { None } else { Some(reason) }, agent.id],
    )?;
    let event_id = crate::events::append(
        conn,
        "AGENT_OFF_DUTY",
        &agent.id,
        "agent",
        &agent.id,
        serde_json::json!({ "since": now, "reason": reason }),
    )?;
    Ok(Some((event_id, now)))
}

/// 上班：清掉下班标记，恢复接活。本来在岗时返回 `None`。
pub fn set_on(conn: &Connection, agent: &Agent) -> Result<Option<i64>> {
    let since = match agent.off_duty_at {
        Some(value) => value,
        None => return Ok(None),
    };
    let now = now_ts();
    conn.execute(
        "UPDATE agents SET off_duty_at = NULL, off_duty_reason = NULL WHERE id = ?1",
        params![agent.id],
    )?;
    let event_id = crate::events::append(
        conn,
        "AGENT_ON_DUTY",
        &agent.id,
        "agent",
        &agent.id,
        serde_json::json!({ "was_off_since": since, "off_secs": (now - since).max(0) }),
    )?;
    Ok(Some(event_id))
}