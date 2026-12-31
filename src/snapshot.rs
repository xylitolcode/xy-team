use crate::error::{AppError, ErrorCode, Result};
use crate::util::now_ts;
use rusqlite::types::{ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Map, Value};

/// 导入顺序：被引用的表在前
pub const TABLES: &[&str] = &[
    "projects",
    "agents",
    "counters",
    "milestones",
    "tasks",
    "task_rounds",
    "task_versions",
    "notes",
    "task_participants",
    "task_dependencies",
    "deadlock_watches",
    "pits",
    "messages",
    "decisions",
    "events",
    "notifications",
    "agent_event_cursors",
    "agent_tail_cursors",
    "idempotency",
];

fn columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        ValueRef::Blob(b) => json!(format!("<blob:{} bytes>", b.len())),
    }
}

fn dump_table(conn: &Connection, table: &str) -> Result<Vec<Value>> {
    let cols = columns(conn, table)?;
    let list = cols
        .iter()
        .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {list} FROM \"{table}\" ORDER BY rowid");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut item = Map::new();
        for (index, col) in cols.iter().enumerate() {
            item.insert(col.clone(), cell(row.get_ref(index)?));
        }
        out.push(Value::Object(item));
    }
    Ok(out)
}

/// 全表快照。schema_version 与实际库版本一致才允许导回去。
pub fn export(conn: &Connection, schema_version: u32) -> Result<Value> {
    let mut tables = Map::new();
    let mut counts = Map::new();
    for table in TABLES {
        let rows = dump_table(conn, table)?;
        counts.insert((*table).to_string(), json!(rows.len()));
        tables.insert((*table).to_string(), Value::Array(rows));
    }

    Ok(json!({
        "protocol_version": crate::config::PROTOCOL_VERSION,
        "schema_version": schema_version,
        "exported_at": now_ts(),
        "tables": tables,
        "counts": counts,
    }))
}

struct JsonParam(Value);

impl ToSql for JsonParam {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        use rusqlite::types::Value as SqlValue;
        let value = match &self.0 {
            Value::Null => SqlValue::Null,
            Value::Bool(b) => SqlValue::Integer(*b as i64),
            Value::Number(n) => match n.as_i64() {
                Some(i) => SqlValue::Integer(i),
                None => SqlValue::Real(n.as_f64().unwrap_or(0.0)),
            },
            Value::String(s) => SqlValue::Text(s.clone()),
            other => SqlValue::Text(other.to_string()),
        };
        Ok(ToSqlOutput::Owned(value))
    }
}

fn insert_row(tx: &Connection, table: &str, row: &Map<String, Value>) -> Result<()> {
    if row.is_empty() {
        return Ok(());
    }
    let mut cols = Vec::new();
    let mut holes = Vec::new();
    let mut params: Vec<JsonParam> = Vec::new();
    for (col, value) in row {
        cols.push(format!("\"{}\"", col.replace('"', "\"\"")));
        holes.push("?");
        params.push(JsonParam(value.clone()));
    }
    let sql = format!(
        "INSERT INTO \"{table}\" ({}) VALUES ({})",
        cols.join(", "),
        holes.join(", ")
    );
    let refs: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();
    tx.execute(&sql, refs.as_slice())?;
    Ok(())
}

fn business_rows(conn: &Connection) -> Result<i64> {
    let mut total = 0;
    for table in ["agents", "tasks", "messages", "decisions", "events"] {
        total += crate::db::row_count(conn, table)?;
    }
    Ok(total)
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub tables: Vec<(String, usize)>,
    pub cleared: i64,
    pub project_kept: bool,
}

/// 整体替换导入。force 才允许覆盖已有业务数据。
pub fn import(
    conn: &mut Connection,
    snapshot: &Value,
    force: bool,
    local_project: (&str, &str, &str),
) -> Result<ImportReport> {
    let schema_version = snapshot
        .get("schema_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            AppError::new(ErrorCode::SnapshotInvalid, "快照缺少 schema_version，不是 team export 生成的")
        })?;
    let protocol = snapshot
        .get("protocol_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    if protocol != crate::config::PROTOCOL_VERSION {
        return Err(AppError::new(
            ErrorCode::SnapshotInvalid,
            format!(
                "快照协议版本 {protocol} 与本机 {} 不一致",
                crate::config::PROTOCOL_VERSION
            ),
        ));
    }

    let current = crate::db::migrate::current_version(conn)?;
    if schema_version as u32 != current {
        return Err(AppError::new(
            ErrorCode::SnapshotVersionMismatch,
            format!("快照 schema v{schema_version} 与本机 v{current} 不一致，无法直接导入"),
        ));
    }

    let tables = snapshot
        .get("tables")
        .and_then(Value::as_object)
        .ok_or_else(|| AppError::new(ErrorCode::SnapshotInvalid, "快照缺少 tables 节点"))?;

    let existing = business_rows(conn)?;
    if existing > 0 && !force {
        return Err(AppError::new(
            ErrorCode::SnapshotTargetNotEmpty,
            format!("目标库已有 {existing} 行业务数据，如需整体替换请加 --force"),
        ));
    }

    let local_mode: String = conn
        .query_row(
            "SELECT mode FROM projects ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| "auto".to_string());

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // events 有 before update/delete 触发器，导入前先摘下来，导完原样装回去
    let mut triggers: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND sql IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            triggers.push(row?);
        }
    }
    for (name, _) in &triggers {
        tx.execute(&format!("DROP TRIGGER IF EXISTS \"{name}\""), [])?;
    }

    let mut cleared = 0;
    for table in TABLES.iter().rev() {
        cleared += tx.execute(&format!("DELETE FROM \"{table}\""), [])? as i64;
    }

    let mut report = ImportReport { cleared, ..Default::default() };
    for table in TABLES {
        let rows = match tables.get(*table).and_then(Value::as_array) {
            Some(rows) => rows.clone(),
            None => {
                // projects 必须有；其他表缺了就当空表
                Vec::new()
            }
        };
        let mut inserted = 0;
        for row in &rows {
            let obj = row.as_object().ok_or_else(|| {
                AppError::new(ErrorCode::SnapshotInvalid, format!("{table} 中出现了非对象行"))
            })?;
            insert_row(&tx, table, obj)?;
            inserted += 1;
        }
        report.tables.push(((*table).to_string(), inserted));
    }

    // 项目标识对齐本地，否则凭证目录对不上，join 出来的 token 全部失效
    let changed = tx.execute(
        "UPDATE projects SET id = ?1, name = ?2, root_path = ?3 WHERE rowid = (SELECT MAX(rowid) FROM projects)",
        rusqlite::params![local_project.0, local_project.1, local_project.2],
    )?;
    if changed == 0 {
        // 老快照里 projects 是空表，补一行本地真身
        tx.execute(
            "INSERT INTO projects (id, name, root_path, created_at, protocol_version)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                local_project.0,
                local_project.1,
                local_project.2,
                now_ts(),
                crate::config::PROTOCOL_VERSION
            ],
        )?;
    }
    report.project_kept = true;

    // 模式描述的是「这台机器怎么用」，不是数据：导入别人导出的快照之后，
    // 本机的模式保持原样，别被对方的 solo / concurrent 接管。
    tx.execute(
        "UPDATE projects SET mode = ?1 WHERE rowid = (SELECT MAX(rowid) FROM projects)",
        rusqlite::params![local_mode],
    )?;

    for (_, sql) in &triggers {
        tx.execute_batch(sql)?;
    }

    tx.commit()?;
    Ok(report)
}