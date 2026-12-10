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

pub fn read_cursor(conn: &Connection, agent_id: &str) -> Result<i64> {
    let value: Option<i64> = conn
        .query_row(
            "SELECT last_event_id FROM agent_event_cursors WHERE agent_id = ?1",
            params![agent_id],
            |r| r.get(0),
        )
        .ok();
    Ok(value.unwrap_or(0))
}

pub fn write_cursor(conn: &Connection, agent_id: &str, event_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO agent_event_cursors (agent_id, last_event_id, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(agent_id) DO UPDATE SET last_event_id = ?2, updated_at = ?3",
        params![agent_id, event_id, crate::util::now_ts()],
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
}

/// 阻塞等待：每轮开一个新的只读连接，不做长事务
pub fn wait(
    db_path: &Path,
    agent_id: &str,
    cursor: i64,
    filter: &Filter,
    timeout: Duration,
    interval: Duration,
) -> Result<WaitOutcome> {
    install_ctrlc_handler();

    let start = Instant::now();
    let current = cursor;
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err(AppError::new(ErrorCode::Interrupted, "已中断等待"));
        }

        let conn = crate::db::open_readonly(db_path)?;
        if let Some(event) = find_next(&conn, agent_id, current, filter)? {
            let id = event.id;
            drop(conn);
            let write_conn = crate::db::open(db_path)?;
            write_cursor(&write_conn, agent_id, id)?;
            return Ok(WaitOutcome { event, cursor: id });
        }
        drop(conn);

        if start.elapsed() >= timeout {
            return Err(AppError::new(
                ErrorCode::Timeout,
                format!("等待超时（{} 秒内没有匹配事件）", timeout.as_secs()),
            ));
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        std::thread::sleep(interval.min(remaining.max(Duration::from_millis(10))));
    }
}

fn install_ctrlc_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            INTERRUPTED.store(true, Ordering::SeqCst);
        });
    });
}

pub fn event_line(event: &Event) -> String {
    let who = event
        .actor_name
        .clone()
        .unwrap_or_else(|| event.actor.clone());
    format!(
        "#{:<4} {:<22} {:<14} {} · {}",
        event.id,
        event.event_type,
        who,
        ago(event.created_at),
        event.entity_id.chars().take(8).collect::<String>()
    )
}