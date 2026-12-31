use crate::error::{AppError, ErrorCode, Result};
use rusqlite::{Connection, TransactionBehavior};

/// 迁移脚本编译进二进制，按版本号升序应用
/// 新增表结构时追加 (2, include_str!("../../migrations/0002_xxx.sql"))
pub const MIGRATIONS: &[(u32, &str)] = &[
    (1, include_str!("../../migrations/0001_init.sql")),
    (2, include_str!("../../migrations/0002_decision_code.sql")),
    (3, include_str!("../../migrations/0003_participants.sql")),
    (4, include_str!("../../migrations/0004_milestone_pit.sql")),
    (5, include_str!("../../migrations/0005_tail_cursor.sql")),
    (6, include_str!("../../migrations/0006_cursor_per_filter.sql")),
    (7, include_str!("../../migrations/0007_message_verdict.sql")),
    (8, include_str!("../../migrations/0008_project_mode.sql")),
    (9, include_str!("../../migrations/0009_agent_duty.sql")),
    (10, include_str!("../../migrations/0010_message_closed_loop.sql")),
    (11, include_str!("../../migrations/0011_steward.sql")),
    (12, include_str!("../../migrations/0012_rounds_notes.sql")),
    (13, include_str!("../../migrations/0013_task_versions_deadlock.sql")),
];

#[derive(Debug, Clone)]
pub struct MigrateReport {
    #[allow(dead_code)] // 供后续升级流程展示迁移路径
    pub from: u32,
    pub to: u32,
    pub applied: Vec<u32>,
}

pub fn latest_version() -> u32 {
    MIGRATIONS.last().map(|m| m.0).unwrap_or(0)
}

pub fn current_version(conn: &Connection) -> Result<u32> {
    let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    Ok(v.max(0) as u32)
}

/// 幂等：已经是最新版本时什么也不做
pub fn migrate(conn: &mut Connection) -> Result<MigrateReport> {
    let from = current_version(conn)?;
    let latest = latest_version();

    if from > latest {
        return Err(AppError::new(
            ErrorCode::Db,
            format!("数据库 schema 版本 v{from} 高于程序支持的 v{latest}，请升级 CLI"),
        ));
    }

    let mut applied = Vec::new();
    for (version, sql) in MIGRATIONS {
        if *version <= from {
            continue;
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(sql)?;
        // user_version 是事务性的，与建表同生共死
        tx.pragma_update(None, "user_version", *version as i64)?;
        tx.commit()?;
        applied.push(*version);
    }

    Ok(MigrateReport { from, to: current_version(conn)?, applied })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 停在 v9 的库：迁移 1..=9 全部应用过，user_version 也回拨到 9
    fn conn_at_v9() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        for (version, sql) in MIGRATIONS {
            if *version > 9 {
                break;
            }
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 9i64).unwrap();
        conn
    }

    fn seeded_v9() -> Connection {
        let conn = conn_at_v9();
        conn.execute(
            "INSERT INTO agents (id, name, role, capabilities, status, token_hash, last_seen_at, created_at)
             VALUES ('a1', 'a1', NULL, '[]', 'idle', 'h1', 0, 0),
                    ('a2', 'a2', NULL, '[]', 'idle', 'h2', 0, 0)",
            [],
        )
        .unwrap();
        // 已结案的老消息：replied_at 有值
        conn.execute(
            "INSERT INTO messages (id, code, from_agent, to_agent, type, subject, body, status, created_at, replied_at)
             VALUES ('m1', 'MSG-001', 'a1', 'a2', 'request', 's', 'b', 'resolved', 100, 150)",
            [],
        )
        .unwrap();
        // 还挂着的回复
        conn.execute(
            "INSERT INTO messages (id, code, from_agent, to_agent, type, subject, body, status, created_at, parent_id)
             VALUES ('m2', 'MSG-002', 'a2', 'a1', 'response', 's', 'b', 'pending', 160, 'm1')",
            [],
        )
        .unwrap();
        conn
    }

    fn opt_i64(conn: &Connection, sql: &str) -> Option<i64> {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn v10_backfills_closed_at_only_for_settled_rows() {
        let mut conn = seeded_v9();
        let report = migrate(&mut conn).unwrap();
        // 只断言「从 v9 起步必然先应用 10」，后面再加迁移不该让这条用例失效
        assert_eq!(report.to, latest_version());
        assert_eq!(report.applied.first(), Some(&10));

        assert_eq!(
            opt_i64(&conn, "SELECT closed_at FROM messages WHERE id = 'm1'"),
            Some(150),
            "已结案的老消息要补上结案时间，优先取 replied_at"
        );
        assert_eq!(
            opt_i64(&conn, "SELECT closed_at FROM messages WHERE id = 'm2'"),
            None,
            "还挂着的老消息不能被误标成结案"
        );
    }

    #[test]
    fn v10_backfills_thread_roots() {
        let mut conn = seeded_v9();
        migrate(&mut conn).unwrap();

        let root1: String =
            conn.query_row("SELECT root_id FROM messages WHERE id = 'm1'", [], |r| r.get(0)).unwrap();
        let root2: String =
            conn.query_row("SELECT root_id FROM messages WHERE id = 'm2'", [], |r| r.get(0)).unwrap();
        assert_eq!(root1, "m1", "根消息自己就是根");
        assert_eq!(root2, "m1", "回复要指回根，而不是指回自己");
    }

    #[test]
    fn v13_backfills_task_versions_for_existing_tasks() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (version, sql) in MIGRATIONS {
            if *version > 12 {
                break;
            }
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 12i64).unwrap();
        conn.execute(
            "INSERT INTO agents (id, name, role, capabilities, status, token_hash, last_seen_at, created_at)
             VALUES ('a1', 'a1', NULL, '[]', 'idle', 'h1', 0, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tasks (id, code, title, status, assignee, created_by, created_at, updated_at)
             VALUES ('t1', 'TASK-001', '老卡', 'in_progress', 'a1', 'a1', 0, 0)",
            [],
        )
        .unwrap();

        let report = migrate(&mut conn).unwrap();
        assert_eq!(report.applied.first(), Some(&13));

        let task_version: i64 = conn
            .query_row("SELECT version FROM tasks WHERE id = 't1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(task_version, 1, "老任务升级后版本号是 1");

        let (version, reason, snapshot): (i64, String, String) = conn
            .query_row(
                "SELECT version, reason, snapshot FROM task_versions WHERE task_id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(version, 1);
        assert_eq!(reason, "建卡");
        let snap: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
        assert_eq!(snap["title"], "老卡");
        assert_eq!(snap["status"], "in_progress");
        assert!(snap["acceptance"].is_array(), "验收标准应为数组: {snap}");
    }

    #[test]
    fn migration_is_idempotent_at_latest() {
        let mut conn = seeded_v9();
        migrate(&mut conn).unwrap();
        let again = migrate(&mut conn).unwrap();
        assert!(again.applied.is_empty(), "已经是最新版就什么也不做");
        assert_eq!(again.to, latest_version());
    }

    /// 老库里的任务没有租约：升级不能凭空给它们加上到期时间，
    /// 否则升级那一刻所有在手任务都会被判成「僵尸持有者」而批量回收。
    #[test]
    fn v11_leaves_existing_tasks_without_lease() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (version, sql) in MIGRATIONS {
            if *version > 10 {
                break;
            }
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 10i64).unwrap();
        conn.execute(
            "INSERT INTO agents (id, name, role, capabilities, status, token_hash, last_seen_at, created_at)
             VALUES ('a1', 'a1', NULL, '[]', 'idle', 'h1', 0, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tasks (id, code, title, status, assignee, created_by, created_at, updated_at)
             VALUES ('t1', 'TASK-001', '老卡', 'in_progress', 'a1', 'a1', 0, 0)",
            [],
        )
        .unwrap();

        let report = migrate(&mut conn).unwrap();
        assert_eq!(report.to, latest_version());
        assert_eq!(report.applied.first(), Some(&11));

        assert_eq!(
            opt_i64(&conn, "SELECT lease_expires_at FROM tasks WHERE id = 't1'"),
            None,
            "老任务不该在升级时被塞进租约"
        );
        assert_eq!(
            conn.query_row("SELECT steward_agent_id FROM projects", [], |r| r.get::<_, Option<String>>(0))
                .unwrap_or(None),
            None,
            "升级后主理人仍然是未任命"
        );
    }
}