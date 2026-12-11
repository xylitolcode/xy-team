//! 命令尾巴：每条命令跑完，顺手把「我还没见过的事」带出来。
//!
//! Agent 不会没事盯着收件箱，但每条命令都会看一眼输出。所以把新通知挂在输出末尾，
//! 被动接收就成立了；看过就推进游标，同样的东西不再重复念。
//!
//! 游标与 `team wait` 分开：wait 是阻塞等一条并推进它自己的游标，
//! 尾巴是搭车看一眼。共用游标的话，尾巴会把 wait 该等的事悄悄吃掉。

use crate::error::Result;
use crate::util::now_ts;
use crate::wait::{describe, Event};
use rusqlite::{params, Connection};

const EVENT_COLS: &str = "e.id, e.type, e.actor,
                          (SELECT name FROM agents WHERE agents.id = e.actor) AS actor_name,
                          e.entity_type, e.entity_id, e.payload, e.created_at";

fn read_cursor(conn: &Connection, agent_id: &str) -> Result<i64> {
    let value: Option<i64> = conn
        .query_row(
            "SELECT last_event_id FROM agent_tail_cursors WHERE agent_id = ?1",
            params![agent_id],
            |r| r.get(0),
        )
        .ok();
    Ok(value.unwrap_or(0))
}

fn write_cursor(conn: &Connection, agent_id: &str, event_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO agent_tail_cursors (agent_id, last_event_id, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(agent_id) DO UPDATE SET last_event_id = ?2, updated_at = ?3",
        params![agent_id, event_id, now_ts()],
    )?;
    Ok(())
}

/// 取出还没见过、并且确实是发给我的事件，然后推进游标。
/// `limit` 只控制返回多少条，游标一律推进到已读的最大序号，免得老事件反复出现。
pub fn take(conn: &mut Connection, agent_id: &str, limit: i64) -> Result<Vec<String>> {
    let cursor = read_cursor(conn, agent_id)?;
    let (lines, shown, newest) = {
        let sql = format!(
            "SELECT {EVENT_COLS} FROM events e
             WHERE e.id > ?1
               AND EXISTS (SELECT 1 FROM notifications n WHERE n.event_id = e.id AND n.recipient = ?2)
             ORDER BY e.id ASC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![cursor, agent_id, limit], |row| {
            let raw: String = row.get(6)?;
            Ok(Event {
                id: row.get(0)?,
                event_type: row.get(1)?,
                actor: row.get(2)?,
                actor_name: row.get(3)?,
                entity_type: row.get(4)?,
                entity_id: row.get(5)?,
                payload: serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null),
                created_at: row.get(7)?,
            })
        })?;

        let mut lines = Vec::new();
        let mut shown = Vec::new();
        let mut newest = cursor;
        for row in rows {
            let event = row?;
            newest = newest.max(event.id);
            shown.push(event.id);
            lines.push(describe(conn, &event));
        }
        (lines, shown, newest)
    };

    if newest > cursor {
        // 推进尾巴游标 + 把「真正念出来的这几条」标成已投递，同一事务：
        // 只推进游标不标已读，收件箱会一直挂着它们；反过来把 newest 之前的
        // 全部标掉，则会把没念出来的 backlog 也算成看过，那又是一次静默丢件。
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        write_cursor(&tx, agent_id, newest)?;
        for event_id in &shown {
            crate::events::acknowledge_one(&tx, agent_id, *event_id)?;
        }
        tx.commit()?;
    }
    Ok(lines)
}

/// 还有多少条没带出来的（尾巴最多展示 5 条，剩下的给个计数）
pub fn backlog(conn: &Connection, agent_id: &str) -> Result<i64> {
    let cursor = read_cursor(conn, agent_id)?;
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM events e
         WHERE e.id > ?1
           AND EXISTS (SELECT 1 FROM notifications n WHERE n.event_id = e.id AND n.recipient = ?2)",
        params![cursor, agent_id],
        |r| r.get(0),
    )?;
    Ok(count)
}