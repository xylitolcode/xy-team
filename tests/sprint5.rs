use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

fn unique(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("team5-{tag}-{nanos}")
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(unique(tag));
        let root = base.join("project");
        let home = base.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let sandbox = Self { root, home };
        assert!(sandbox.raw(&["init", "--name", "sandbox"]).status.success());
        sandbox
    }

    fn raw(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_team"))
            .args(args)
            .current_dir(&self.root)
            .env("LOCALAPPDATA", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env_remove("TEAM_AGENT_ID")
            .env_remove("TEAM_TOKEN")
            .output()
            .expect("team 运行失败")
    }

    fn json(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    fn fail(&self, args: &[&str]) -> (Option<i32>, Value) {
        let mut full = vec!["--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        let err: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
        (out.status.code(), err)
    }

    fn join(&self, name: &str, role: &str) {
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.root.join(".agent-team").join("state").join("team.db"))
            .unwrap()
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.root.join(".agent-team").join("config.toml")).unwrap()
    }

    fn snapshot(&self) -> Value {
        let out = self.raw(&["--format", "json", "export"]);
        assert!(out.status.success(), "{}", stderr(&out));
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["data"].clone()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn count(snapshot: &Value, table: &str) -> u64 {
    snapshot["counts"][table].as_u64().unwrap_or(0)
}

fn seeded(tag: &str) -> (Sandbox, PathBuf) {
    let s = Sandbox::new(tag);
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let a = s.json("human", &["task", "create", "数据层", "--role", "backend"]);
    let a = a["data"]["task"]["code"].as_str().unwrap().to_string();
    let b = s.json("human", &["task", "create", "接口层", "--role", "backend"]);
    let b = b["data"]["task"]["code"].as_str().unwrap().to_string();
    s.json("human", &["task", "depend", &b, &a, "--type", "hard"]);
    s.json("backend", &["task", "claim", &a]);
    s.json(
        "frontend",
        &["msg", "send", "--to", "backend", "--type", "question", "--subject", "字段命名", "--body", "snake_case"],
    );
    s.json("backend", &["decision", "propose", "统一用 JWT", "--scope", "backend"]);
    s.json("human", &["decision", "accept", "DEC-001"]);

    let out_file = s.root.join("snapshot.json");
    let out = s.raw(&["export", "--out", out_file.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    (s, out_file)
}

#[test]
fn export_writes_full_snapshot() {
    let (s, file) = seeded("export");
    let raw = std::fs::read_to_string(&file).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();

    assert_eq!(v["protocol_version"].as_str().unwrap(), "1");
    assert_eq!(v["schema_version"].as_u64().unwrap(), 10);
    assert_eq!(count(&v, "agents"), 3);
    assert_eq!(count(&v, "tasks"), 2);
    assert_eq!(count(&v, "task_participants"), 0);
    assert_eq!(count(&v, "task_dependencies"), 1);
    assert_eq!(count(&v, "messages"), 1);
    assert_eq!(count(&v, "decisions"), 1);
    assert_eq!(count(&v, "milestones"), 0);
    assert_eq!(count(&v, "pits"), 0);
    assert!(count(&v, "events") >= 8, "事件数不对: {}", count(&v, "events"));
    assert!(count(&v, "notifications") >= 1);

    // stdout 版本也能直接拿到完整快照
    let inline = s.snapshot();
    assert_eq!(count(&inline, "tasks"), 2);
}

#[test]
fn import_replaces_target_and_restores_triggers() {
    let (source, file) = seeded("import");
    let source_snapshot = source.snapshot();

    let target = Sandbox::new("import-target");
    let out = target.raw(&["import", "--in", file.to_str().unwrap(), "--force"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let after = target.snapshot();
    for table in ["agents", "tasks", "task_dependencies", "messages", "decisions", "events", "notifications"] {
        assert_eq!(
            count(&after, table),
            count(&source_snapshot, table),
            "{table} 行数不一致"
        );
    }

    // 项目标识对齐本地配置，不能变成源库的 id
    let local_id = after["tables"]["projects"][0]["id"].as_str().unwrap().to_string();
    let source_id = source_snapshot["tables"]["projects"][0]["id"].as_str().unwrap();
    assert_ne!(&local_id, source_id);
    assert!(target.config().contains(&local_id), "本地 config 与库内 project id 不一致");

    // events 触发器已被原样装回
    let conn = target.db();
    conn.execute(
        "INSERT INTO events (event_uuid, type, actor, entity_type, entity_id, created_at)
         VALUES ('probe', 'PROBE', 'x', 'x', 'x', 0)",
        [],
    )
    .unwrap();
    assert!(
        conn.execute("UPDATE events SET type = 'TAMPER' WHERE event_uuid = 'probe'", []).is_err(),
        "events 更新应被拒绝"
    );
    assert!(
        conn.execute("DELETE FROM events WHERE event_uuid = 'probe'", []).is_err(),
        "events 删除应被拒绝"
    );

    // 任务状态原样保留
    let claimed = after["tables"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["status"] == "claimed")
        .count();
    assert_eq!(claimed, 1);
}

#[test]
fn import_refuses_non_empty_target_without_force() {
    let (_source, file) = seeded("guard");

    let target = Sandbox::new("guard-target");
    target.join("human", "human");
    target.json("human", &["task", "create", "本地已有任务", "--role", "backend"]);

    let (exit, err) = target.fail(&["import", "--in", file.to_str().unwrap()]);
    assert_eq!(exit, Some(1));
    assert_eq!(
        err["error"]["code"].as_str().unwrap(),
        "SNAPSHOT_TARGET_NOT_EMPTY"
    );

    // 本地数据没被动过
    let after = target.snapshot();
    assert_eq!(count(&after, "tasks"), 1);

    let out = target.raw(&["import", "--in", file.to_str().unwrap(), "--force"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let after = target.snapshot();
    assert_eq!(count(&after, "tasks"), 2);
}

#[test]
fn import_rejects_bad_snapshots() {
    let target = Sandbox::new("bad");

    let broken = target.root.join("broken.json");
    std::fs::write(&broken, "{ 不是 json").unwrap();
    let (exit, err) = target.fail(&["import", "--in", broken.to_str().unwrap()]);
    assert_eq!(exit, Some(1));
    assert_eq!(err["error"]["code"].as_str().unwrap(), "SNAPSHOT_INVALID");

    let (_source, file) = seeded("bad-src");
    let raw = std::fs::read_to_string(&file).unwrap();
    let mut v: Value = serde_json::from_str(&raw).unwrap();
    v["schema_version"] = Value::from(99);
    let wrong = target.root.join("wrong.json");
    std::fs::write(&wrong, serde_json::to_string(&v).unwrap()).unwrap();

    let (exit, err) = target.fail(&["import", "--in", wrong.to_str().unwrap(), "--force"]);
    assert_eq!(exit, Some(1));
    assert_eq!(
        err["error"]["code"].as_str().unwrap(),
        "SNAPSHOT_VERSION_MISMATCH"
    );

    let (exit, err) = target.fail(&["import", "--in", file.to_str().unwrap(), "--mode", "merge"]);
    assert_eq!(exit, Some(2));
    assert_eq!(err["error"]["code"].as_str().unwrap(), "USAGE_ERROR");
}