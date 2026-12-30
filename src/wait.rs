use crate::error::{AppError, ErrorCode, Result};
use crate::util::ago;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub id: i64,
    #[serde(rename = "type")]
    pub event_type: String,
    pub actor: String,
    pub actor_name: Option<String>,
    pub entity_type: String,
    pub entity_id: String,
    pub payload: Value,
    pub created_at: i64,
}

const COLS: &str = "e.id, e.type, e.actor,
                    (SELECT name FROM agents WHERE agents.id = e.actor) AS actor_name,
                    e.entity_type, e.entity_id, e.payload, e.created_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
    let raw: String = row.get(6)?;
    Ok(Event {
        id: row.get(0)?,
        event_type: row.get(1)?,
        actor: row.get(2)?,
        actor_name: row.get(3)?,
        entity_type: row.get(4)?,
        entity_id: row.get(5)?,
        payload: serde_json::from_str(&raw).unwrap_or(Value::Null),
        created_at: row.get(7)?,
    })
}

/// 读某条游标。`filter_key` 为空串表示「不过滤」，旧库的行正好落在这个键上。
pub fn read_cursor(conn: &Connection, agent_id: &str, filter_key: &str) -> Result<i64> {
    let value: Option<i64> = conn
        .query_row(
            "SELECT last_event_id FROM agent_event_cursors WHERE agent_id = ?1 AND filter_key = ?2",
            params![agent_id, filter_key],
            |r| r.get(0),
        )
        .ok();
    Ok(value.unwrap_or(0))
}

pub fn write_cursor(
    conn: &Connection,
    agent_id: &str,
    filter_key: &str,
    event_id: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO agent_event_cursors (agent_id, filter_key, last_event_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(agent_id, filter_key) DO UPDATE SET last_event_id = excluded.last_event_id,
                                                          updated_at = excluded.updated_at",
        params![agent_id, filter_key, event_id, crate::util::now_ts()],
    )?;
    Ok(())
}

/// 历史事件查询（不受游标影响）
pub fn list(
    conn: &Connection,
    since: Option<i64>,
    event_type: Option<&str>,
    limit: i64,
) -> Result<Vec<Event>> {
    let mut sql = format!("SELECT {COLS} FROM events e WHERE e.id > :since");
    if event_type.is_some() {
        sql.push_str(" AND e.type = :type");
    }
    sql.push_str(" ORDER BY e.id ASC LIMIT :limit");

    let mut stmt = conn.prepare(&sql)?;
    let since = since.unwrap_or(0);
    let rows = match event_type {
        Some(t) => {
            let rows = stmt.query_map(
                rusqlite::named_params! {
                    ":since": since,
                    ":type": t,
                    ":limit": limit,
                },
                from_row,
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
        None => {
            let rows = stmt.query_map(
                rusqlite::named_params! {
                    ":since": since,
                    ":limit": limit,
                },
                from_row,
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
    };
    Ok(rows)
}

/// 最新的 N 条事件，倒序。**只读**，给 TUI 的事件流用。
///
/// `list` 是「游标之后有哪些」，天然升序；看板要的是「最近发生了什么」，
/// 升序取 limit 只会拿到最早的 N 条（这个坑 `team event list` 已经踩过）。
pub fn recent(conn: &Connection, limit: i64) -> Result<Vec<Event>> {
    let sql = format!("SELECT {COLS} FROM events e ORDER BY e.id DESC LIMIT ?1");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit], from_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[derive(Debug, Default, Clone)]
pub struct Filter {
    pub from: Option<String>,
    pub task_id: Option<String>,
    pub event_type: Option<String>,
}
impl Filter {
    pub fn is_empty(&self) -> bool {
        self.from.is_none() && self.task_id.is_none() && self.event_type.is_none()
    }

    /// 游标键。同一个 Agent 在不同过滤条件下各走各的游标。
    ///
    /// 不这么分的话，`wait --task X` 命中一条就把唯一的游标跳到那条，
    /// 中间不匹配该过滤的事件全被跳过，再也读不到——这就是「等一条消息，
    /// 别的活就聋了」的根。段序固定，同样的过滤条件永远算出同一个键。
    ///
    /// 注：DEC-002 定的「一个 Agent 一个事件游标，不按过滤条件分叉」已被
    /// schema v6 取代（见 migrations/0006）。决策表里的老记录没回填，以这里和
    /// README §4.9 为准。
    pub fn key(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(from) = &self.from {
            parts.push(format!("from:{from}"));
        }
        if let Some(task) = &self.task_id {
            parts.push(format!("task:{task}"));
        }
        if let Some(event_type) = &self.event_type {
            parts.push(format!("ev:{event_type}"));
        }
        parts.join("|")
    }
}

/// 在只读快照上找下一条匹配事件
pub fn find_next(
    conn: &Connection,
    agent_id: &str,
    cursor: i64,
    filter: &Filter,
) -> Result<Option<Event>> {
    let mut clauses = vec!["e.id > ?1".to_string()];
    let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(cursor)];
    let mut index = 2usize;

    if let Some(t) = &filter.event_type {
        clauses.push(format!("e.type = ?{index}"));
        binds.push(Box::new(t.clone()));
        index += 1;
    }
    if let Some(from) = &filter.from {
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM messages m WHERE m.id = e.entity_id AND m.from_agent = ?{index} AND m.to_agent = ?{})",
            index + 1
        ));
        binds.push(Box::new(from.clone()));
        binds.push(Box::new(agent_id.to_string()));
        index += 2;
    }
    if let Some(task_id) = &filter.task_id {
        clauses.push(format!(
            "((e.entity_type = 'task' AND e.entity_id = ?{index})
              OR EXISTS (SELECT 1 FROM messages m WHERE m.id = e.entity_id AND m.task_id = ?{index}))"
        ));
        binds.push(Box::new(task_id.clone()));
        index += 1;
    }
    if filter.is_empty() {
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM notifications n WHERE n.event_id = e.id AND n.recipient = ?{index})"
        ));
        binds.push(Box::new(agent_id.to_string()));
    }

    let sql = format!(
        "SELECT {COLS} FROM events e WHERE {} ORDER BY e.id ASC LIMIT 1",
        clauses.join(" AND ")
    );
    let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let found = stmt.query_row(refs.as_slice(), from_row).ok();
    Ok(found)
}

pub struct WaitOutcome {
    pub event: Event,
    pub cursor: i64,
    /// 这次等待用的游标键，回给调用方看，便于排查「为什么又收到同一条」
    pub filter_key: String,
}

/// 唤醒文件的修改时间；文件不在或读不到就是 None（退化成纯轮询）
fn wake_stamp(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

/// 阻塞等待：每轮开一个新的只读连接，不做长事务。
///
/// 两条路并行：
/// - `interval` 到点就查一次库，这是**安全网**：即使对手是不知道唤醒文件的旧版本二进制，
///   也照样等得到，不会因为没人摸文件就饿死。
/// - 唤醒文件一变就立刻再查，把响应延迟从「最长一个 interval」压到几十毫秒。
pub fn wait(
    db_path: &Path,
    agent_id: &str,
    cursor: i64,
    filter: &Filter,
    timeout: Duration,
    interval: Duration,
) -> Result<WaitOutcome> {
    install_ctrlc_handler();

    let key = filter.key();
    let start = Instant::now();
    let current = cursor;
    let wake = crate::db::wake_path(db_path);
    let mut seen_wake = wake_stamp(&wake);
    // 第一轮先查，别让「刚发生的事」白等一个 interval
    let mut last_query = start - interval;
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err(AppError::new(ErrorCode::Interrupted, "已中断等待"));
        }

        let stamp = wake_stamp(&wake);
        let woken = stamp != seen_wake;
        if woken || last_query.elapsed() >= interval {
            seen_wake = stamp;
            last_query = Instant::now();

            let conn = crate::db::open_readonly(db_path)?;
            if let Some(event) = find_next(&conn, agent_id, current, filter)? {
                let id = event.id;
                drop(conn);
                // 游标推进与「通知已投递」必须同时落地：只推进游标不标已读，
                // 收件箱会一直挂着这条；只标已读不推进游标，下轮又把它等出来。
                let mut write_conn = crate::db::open(db_path)?;
                {
                    let tx = write_conn.transaction()?;
                    write_cursor(&tx, agent_id, &key, id)?;
                    crate::events::acknowledge_one(&tx, agent_id, id)?;
                    tx.commit()?;
                }
                return Ok(WaitOutcome { event, cursor: id, filter_key: key });
            }
            drop(conn);
        }

        if start.elapsed() >= timeout {
            return Err(AppError::new(
                ErrorCode::Timeout,
                format!("等待超时（{} 秒内没有匹配事件）", timeout.as_secs()),
            ));
        }
        // 醒着的时候每 50ms 看一眼唤醒文件的 mtime，只是 stat，不碰库
        let remaining = timeout.saturating_sub(start.elapsed());
        let tick = WAKE_TICK.min(remaining.max(Duration::from_millis(10)));
        std::thread::sleep(tick);
    }
}

/// 摸唤醒文件的节奏。比它快没意义，比它慢就白等
const WAKE_TICK: Duration = Duration::from_millis(50);

fn install_ctrlc_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            INTERRUPTED.store(true, Ordering::SeqCst);
        });
    });
}

/// 事件类型 → 一个动词。看不懂的英文事件名对 Agent 就是噪音
fn verb_of(event_type: &str) -> &'static str {
    match event_type {
        "TASK_CREATED" => "建卡",
        "TASK_CLAIMED" => "认领",
        "TASK_ASSIGNED" => "指派",
        "TASK_STARTED" => "开工",
        "TASK_BLOCKED" => "阻塞",
        "TASK_SUBMITTED" => "提交",
        "TASK_REVIEWED" => "进入审核",
        "TASK_REJECTED" => "打回",
        "TASK_COMPLETED" => "完成",
        "TASK_CANCELLED" => "取消",
        "TASK_RELEASED" => "释放",
        "TASK_DELETED" => "删除",
        "TASK_TRANSFERRED" => "转让",
        "TASK_JOINED" => "加入协作",
        "TASK_LEFT" => "退出协作",
        // deps.rs 实际写的是 CREATED / RESOLVED；ADDED / REMOVED 留着认旧库
        "TASK_DEPENDENCY_CREATED" | "TASK_DEPENDENCY_ADDED" => "加依赖",
        "TASK_DEPENDENCY_RESOLVED" | "TASK_DEPENDENCY_REMOVED" => "去依赖",
        "MESSAGE_CREATED" => "新消息",
        "MESSAGE_REPLIED" => "回复",
        "MESSAGE_ACKNOWLEDGED" => "确认",
        "MESSAGE_RESOLVED" => "解决",
        "MESSAGE_DECLINED" => "拒绝",
        "MESSAGE_CLOSED" => "结案",
        "MILESTONE_CREATED" => "开里程碑",
        "MILESTONE_LOCKED" => "锁定里程碑",
        "MILESTONE_UNLOCKED" => "解锁里程碑",
        "PIT_RECORDED" => "记坑",
        "PIT_RESOLVED" => "填坑",
        "PIT_REOPENED" => "重开坑",
        "DECISION_PROPOSED" => "提案",
        "DECISION_ACCEPTED" => "定案",
        "DECISION_REJECTED" => "否决",
        "STEWARD_ASSIGNED" => "定主理人",
        "FOCUS_SET" => "定目标",
        "FOCUS_CLEARED" => "清目标",
        _ => "事件",
    }
}

fn agent_name(conn: &Connection, id: &str) -> Option<String> {
    conn.query_row("SELECT name FROM agents WHERE id = ?1", params![id], |r| r.get(0))
        .ok()
}

fn entity_code(conn: &Connection, event: &Event) -> Option<String> {
    let sql = match event.entity_type.as_str() {
        "task" => "SELECT code FROM tasks WHERE id = ?1",
        "message" => "SELECT code FROM messages WHERE id = ?1",
        "milestone" => "SELECT code FROM milestones WHERE id = ?1",
        "pit" => "SELECT code FROM pits WHERE id = ?1",
        "decision" => "SELECT code FROM decisions WHERE id = ?1",
        _ => return None,
    };
    conn.query_row(sql, params![event.entity_id], |r| r.get(0)).ok()
}

/// 把一条事件翻成一行人话：谁、对什么、从什么变到什么。
/// 只给 `TASK_STARTED` 加一串 UUID 前缀，等于什么都没说。
pub fn describe(conn: &Connection, event: &Event) -> String {
    let payload = &event.payload;
    let who = event
        .actor_name
        .clone()
        .unwrap_or_else(|| event.actor.clone());
    let code = payload
        .get("code")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| entity_code(conn, event))
        .unwrap_or_else(|| event.entity_id.chars().take(8).collect());

    let mut extra: Vec<String> = Vec::new();
    // 任务的状态迁移：从什么到什么，这是最要紧的一眼
    if event.entity_type == "task" {
        if let (Some(from), Some(to)) = (
            payload.get("from").and_then(Value::as_str),
            payload.get("to").and_then(Value::as_str),
        ) {
            extra.push(format!("{from} → {to}"));
        }
    }
    // 消息：谁是收件人
    if event.entity_type == "message" {
        if let Some(to_id) = payload.get("to").and_then(Value::as_str) {
            if let Some(name) = agent_name(conn, to_id) {
                extra.push(format!("→ {name}"));
            }
        }
    }
    if let Some(title) = payload.get("title").and_then(Value::as_str) {
        extra.push(format!("「{title}」"));
    }
    if let Some(subject) = payload.get("subject").and_then(Value::as_str) {
        extra.push(format!("「{subject}」"));
    }
    // 目标与主理人：事件本身没有任务号，正文才是重点
    if event.event_type == "FOCUS_SET" {
        if let Some(text) = payload.get("text").and_then(Value::as_str) {
            extra.push(format!("「{text}」"));
        }
    }
    if event.event_type == "FOCUS_CLEARED" {
        if let Some(previous) = payload.get("previous").and_then(Value::as_str) {
            extra.push(format!("原目标「{previous}」"));
        }
    }
    if event.event_type == "STEWARD_ASSIGNED" {
        if let Some(to) = payload.get("to").and_then(Value::as_str) {
            extra.push(format!("→ {to}"));
        }
    }
    if let Some(reason) = payload.get("reason").and_then(Value::as_str) {
        extra.push(format!("原因: {reason}"));
    }

    let detail = if extra.is_empty() { String::new() } else { format!(" {}", extra.join(" ")) };
    format!(
        "#{:<4} {} · {}{} · {} · {}",
        event.id,
        who,
        code,
        detail,
        verb_of(&event.event_type),
        ago(event.created_at)
    )
}