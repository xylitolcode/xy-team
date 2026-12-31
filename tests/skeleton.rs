use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const EXPECTED_TABLES: &[&str] = &[
    "agent_event_cursors",
    "agent_tail_cursors",
    "agents",
    "counters",
    "deadlock_watches",
    "decisions",
    "events",
    "idempotency",
    "messages",
    "milestones",
    "notes",
    "notifications",
    "pits",
    "projects",
    "task_dependencies",
    "task_participants",
    "task_rounds",
    "task_versions",
    "tasks",
];

fn temp_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("team-test-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn team(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_team"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("team 二进制运行失败")
}

/// 迁移文件数即最新 schema 版本，加迁移不用改测试
fn latest_schema_version() -> i64 {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    std::fs::read_dir(dir)
        .expect("读不到 migrations 目录")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".sql"))
        .count() as i64
}

#[test]
fn init_creates_skeleton_and_schema() {
    let root = temp_root("init");

    let out = team(&root, &["init"]);
    assert!(out.status.success(), "init 失败: {}", String::from_utf8_lossy(&out.stderr));

    // 目录骨架
    for sub in ["config.toml", "state/team.db", "context/project.md", "artifacts", "runtime", "locks"] {
        let p = root.join(".agent-team").join(sub);
        assert!(p.exists(), "缺少 {sub}");
    }
    assert!(root.join(".gitignore").is_file());

    // schema：版本与表
    let conn = Connection::open(root.join(".agent-team").join("state").join("team.db")).unwrap();
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, latest_schema_version(), "user_version 应等于迁移文件数");

    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(tables, EXPECTED_TABLES, "表清单不符");

    // 触发器：events 只增不改
    conn.execute(
        "INSERT INTO events (event_uuid, type, actor, entity_type, entity_id, created_at)
         VALUES ('e-1', 'TASK_CREATED', 'human', 'task', 't-1', 0)",
        [],
    )
    .unwrap();
    let update_blocked = conn
        .execute("UPDATE events SET type='TAMPERED' WHERE event_uuid='e-1'", [])
        .is_err();
    assert!(update_blocked, "events 更新应被触发器拒绝");

    let delete_blocked = conn.execute("DELETE FROM events WHERE event_uuid='e-1'", []).is_err();
    assert!(delete_blocked, "events 删除应被触发器拒绝");

    // 发号器初值：task / message / decision / milestone / pit
    let counters: i64 = conn.query_row("SELECT COUNT(*) FROM counters", [], |r| r.get(0)).unwrap();
    assert_eq!(counters, 5);

    // WAL 已生效
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode.to_lowercase(), "wal");

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn init_is_idempotent() {
    let root = temp_root("idem");

    let first = team(&root, &["init", "--name", "alpha"]);
    assert!(first.status.success());
    let config_path = root.join(".agent-team").join("config.toml");
    let before = std::fs::read_to_string(&config_path).unwrap();
    assert!(before.contains("alpha"));

    let second = team(&root, &["init", "--name", "beta"]);
    assert!(second.status.success(), "重复 init 不应失败");
    let after = std::fs::read_to_string(&config_path).unwrap();
    assert_eq!(before, after, "重复 init 不得覆盖已有配置");
    assert!(after.contains("alpha"), "项目名应保持首次初始化的值");

    // schema 版本不重复递增
    let schema = team(&root, &["schema", "--format", "json"]);
    assert!(schema.status.success());
    let stdout = String::from_utf8_lossy(&schema.stdout);
    assert!(
        stdout.contains(&format!("\"schema_version\": {}", latest_schema_version())),
        "输出: {stdout}"
    );

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn schema_reports_all_tables() {
    let root = temp_root("schema");
    assert!(team(&root, &["init"]).status.success());

    let out = team(&root, &["schema", "--format", "json"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for table in EXPECTED_TABLES {
        assert!(stdout.contains(table), "schema 输出缺少表 {table}");
    }

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn missing_project_fails_with_code_3() {
    let root = temp_root("noproj");
    let out = team(&root, &["schema"]);
    assert_eq!(out.status.code(), Some(3), "未初始化目录应返回退出码 3");
    std::fs::remove_dir_all(&root).ok();
}