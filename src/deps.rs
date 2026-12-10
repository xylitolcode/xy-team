use crate::agents::Agent;
use crate::error::{AppError, ErrorCode, Result};
use crate::events;
use crate::tasks;
use crate::util::now_ts;
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Serialize;
use serde_json::json;

pub const TYPES: &[&str] = &["hard", "soft", "interface"];

#[derive(Debug, Clone, Serialize)]
pub struct Dependency {
    pub task_code: String,
    pub depends_on_code: String,
    pub dependency_type: String,
    pub depends_on_status: String,
    pub depends_on_title: String,
}

/// 依赖链上游没做完，就算阻塞。cancelled 视为已解除（不会再来）。
pub fn is_open(status: &str) -> bool {
    !matches!(status, "completed" | "cancelled")
}

pub fn of_task(conn: &Connection, task_id: &str) -> Result<Vec<Dependency>> {
    let mut stmt = conn.prepare(
        "SELECT t.code, d.code, dep.dependency_type, d.status, d.title
         FROM task_dependencies dep
         JOIN tasks t  ON t.id = dep.task_id
         JOIN tasks d  ON d.id = dep.depends_on
         WHERE dep.task_id = ?1
         ORDER BY t.code",
    )?;
    let rows = stmt.query_map(params![task_id], |row| {
        Ok(Dependency {
            task_code: row.get(0)?,
            depends_on_code: row.get(1)?,
            dependency_type: row.get(2)?,
            depends_on_status: row.get(3)?,
            depends_on_title: row.get(4)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// 找出从 `from` 顺着依赖能走到的链，用于报环
fn chain_to(conn: &Connection, from_id: &str, target_id: &str) -> Result<Option<Vec<String>>> {
    let mut stmt = conn.prepare(
        "WITH RECURSIVE reach(id, path) AS (
             SELECT depends_on, code FROM task_dependencies d
             JOIN tasks t ON t.id = d.depends_on WHERE d.task_id = ?1
             UNION
             SELECT d.depends_on, reach.path || ' → ' || t2.code
             FROM task_dependencies d
             JOIN reach ON d.task_id = reach.id
             JOIN tasks t2 ON t2.id = d.depends_on
         )
         SELECT path FROM reach WHERE id = ?2 LIMIT 1",
    )?;
    let found = stmt
        .query_row(params![from_id, target_id], |r| r.get::<_, String>(0))
        .ok();
    Ok(found.map(|p| p.split(" → ").map(|s| s.to_string()).collect()))
}

pub fn depend(
    conn: &mut Connection,
    actor: &Agent,
    task_ref: &str,
    depends_on_ref: &str,
    kind: &str,
) -> Result<Dependency> {
    if !TYPES.contains(&kind) {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("依赖类型必须是 {} 之一", TYPES.join(" / ")),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = tasks::get(&tx, task_ref)?;
    let upstream = tasks::get(&tx, depends_on_ref)?;
    if task.id == upstream.id {
        return Err(AppError::new(ErrorCode::Usage, "任务不能依赖自己"));
    }

    // 成环检查：被依赖方是否已经（间接）依赖了本任务
    if let Some(path) = chain_to(&tx, &upstream.id, &task.id)? {
        return Err(AppError::new(
            ErrorCode::DependencyCycle,
            format!("{} 依赖 {} 会成环：{} → {}", task.code, upstream.code, upstream.code, path.join(" → ")),
        )
        .with_details(json!({"cycle": path})));
    }

    let exists: bool = tx
        .query_row(
            "SELECT 1 FROM task_dependencies WHERE task_id = ?1 AND depends_on = ?2",
            params![task.id, upstream.id],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if exists {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{} 已经依赖 {} 了", task.code, upstream.code),
        ));
    }

    tx.execute(
        "INSERT INTO task_dependencies (task_id, depends_on, dependency_type, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![task.id, upstream.id, kind, now_ts()],
    )?;

    let event_id = events::append(
        &tx,
        "TASK_DEPENDENCY_CREATED",
        &actor.id,
        "task",
        &task.id,
        json!({"code": task.code, "depends_on": upstream.code, "type": kind}),
    )?;
    events::notify(&tx, event_id, std::slice::from_ref(&task.created_by))?;

    let deps = of_task(&tx, &task.id)?;
    tx.commit()?;
    deps.into_iter()
        .find(|d| d.depends_on_code == upstream.code)
        .ok_or_else(|| AppError::new(ErrorCode::Internal, "依赖写入后读取失败"))
}

pub fn undepend(
    conn: &mut Connection,
    actor: &Agent,
    task_ref: &str,
    depends_on_ref: &str,
) -> Result<String> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = tasks::get(&tx, task_ref)?;
    let upstream = tasks::get(&tx, depends_on_ref)?;

    let changed = tx.execute(
        "DELETE FROM task_dependencies WHERE task_id = ?1 AND depends_on = ?2",
        params![task.id, upstream.id],
    )?;
    if changed == 0 {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("{} 并不依赖 {}", task.code, upstream.code),
        ));
    }

    events::append(
        &tx,
        "TASK_DEPENDENCY_RESOLVED",
        &actor.id,
        "task",
        &task.id,
        json!({"code": task.code, "depends_on": upstream.code}),
    )?;

    tx.commit()?;
    Ok(format!("{} 不再依赖 {}", task.code, upstream.code))
}

/// 上游全部完成（或取消）才算解除
pub fn blockers(conn: &Connection, task_id: &str) -> Result<Vec<Dependency>> {
    Ok(of_task(conn, task_id)?
        .into_iter()
        .filter(|d| d.dependency_type == "hard" && is_open(&d.depends_on_status))
        .collect())
}

/// 给可用列表用：排除仍被 hard 依赖卡住的任务
pub fn unsatisfied_hard(conn: &Connection, task_id: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM task_dependencies d
         JOIN tasks t ON t.id = d.depends_on
         WHERE d.task_id = ?1 AND d.dependency_type = 'hard'
           AND t.status NOT IN ('completed', 'cancelled')",
        params![task_id],
        |r| r.get(0),
    )?)
}