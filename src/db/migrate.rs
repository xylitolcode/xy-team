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