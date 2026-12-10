use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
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
    format!("team6-{tag}-{nanos}")
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(unique(tag));
        let root = base.join("project");
        let home = base.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let s = Self { root, home };
        assert!(s.raw(&["init", "--name", "sandbox"]).status.success());
        s.join("human", "human");
        s.join("backend", "backend");
        s
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_team"));
        c.current_dir(&self.root)
            .env("LOCALAPPDATA", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env_remove("TEAM_AGENT_ID")
            .env_remove("TEAM_TOKEN");
        c
    }

    fn raw(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().expect("team 运行失败")
    }

    fn json(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    fn fail(&self, agent: &str, args: &[&str]) -> (Option<i32>, Value) {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        let err: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
        (out.status.code(), err)
    }

    fn join(&self, name: &str, role: &str) {
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }

    fn events(&self) -> i64 {
        let conn = rusqlite::Connection::open(
            self.root.join(".agent-team").join("state").join("team.db"),
        )
        .unwrap();
        conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap()
    }

    fn tasks(&self) -> i64 {
        let conn = rusqlite::Connection::open(
            self.root.join(".agent-team").join("state").join("team.db"),
        )
        .unwrap();
        conn.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn same_request_id_runs_once() {
    let s = Sandbox::new("once");
    let before = s.events();

    let first = s.json(
        "human",
        &["--request-id", "req-1", "task", "create", "只建一次", "--role", "backend"],
    );
    let code = first["data"]["task"]["code"].as_str().unwrap().to_string();
    let after_first = s.events();
    assert_eq!(after_first, before + 1);

    let second = s.json(
        "human",
        &["--request-id", "req-1", "task", "create", "只建一次", "--role", "backend"],
    );
    let replayed_code = second["data"]["task"]["code"].as_str().unwrap().to_string();

    assert_eq!(code, replayed_code, "重复请求应返回首次结果");
    assert!(second["data"]["replayed"].as_bool().unwrap(), "应标记为幂等回放");
    assert_eq!(s.events(), after_first, "重复请求不得再写事件");
    assert_eq!(s.tasks(), 1, "重复请求不得再建任务");
}

#[test]
fn different_request_ids_create_different_tasks() {
    let s = Sandbox::new("distinct");
    let a = s.json("human", &["--request-id", "a", "task", "create", "任务甲", "--role", "backend"]);
    let b = s.json("human", &["--request-id", "b", "task", "create", "任务乙", "--role", "backend"]);
    assert_ne!(
        a["data"]["task"]["code"].as_str().unwrap(),
        b["data"]["task"]["code"].as_str().unwrap()
    );
    assert_eq!(s.tasks(), 2);
}

#[test]
fn same_request_id_on_other_command_is_rejected() {
    let s = Sandbox::new("conflict");
    let created = s.json(
        "human",
        &["--request-id", "shared", "task", "create", "任务", "--role", "backend"],
    );
    let code = created["data"]["task"]["code"].as_str().unwrap().to_string();

    let (exit, err) = s.fail(
        "human",
        &["--request-id", "shared", "task", "claim", &code],
    );
    assert_eq!(exit, Some(1));
    assert_eq!(
        err["error"]["code"].as_str().unwrap(),
        "REQUEST_ID_CONFLICT",
        "{err}"
    );
}

#[test]
fn failed_command_frees_the_request_id() {
    let s = Sandbox::new("retry");
    // 第一次：任务不存在，失败
    let (exit, _) = s.fail("backend", &["--request-id", "r-9", "task", "claim", "TASK-999"]);
    assert_eq!(exit, Some(1));

    // 失败不占用 request-id，同一个 id 还能用来做别的事
    let v = s.json(
        "human",
        &["--request-id", "r-9", "task", "create", "补救任务", "--role", "backend"],
    );
    assert_eq!(v["data"]["task"]["code"].as_str().unwrap(), "TASK-001");
}

#[test]
fn concurrent_same_request_id_has_one_winner() {
    let s = Sandbox::new("race");
    let root = Arc::new(s.root.clone());
    let home = Arc::new(s.home.clone());

    let mut handles = Vec::new();
    for _ in 0..6 {
        let root = Arc::clone(&root);
        let home = Arc::clone(&home);
        handles.push(std::thread::spawn(move || {
            Command::new(env!("CARGO_BIN_EXE_team"))
                .args([
                    "--agent", "human", "--format", "json", "--request-id", "same-req",
                    "task", "create", "并发建任务", "--role", "backend",
                ])
                .current_dir(&*root)
                .env("LOCALAPPDATA", &*home)
                .env("XDG_DATA_HOME", &*home)
                .env_remove("TEAM_AGENT_ID")
                .env_remove("TEAM_TOKEN")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        }));
    }

    let ok = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|ok| *ok)
        .count();
    assert!(ok >= 1, "至少要有一次成功");
    assert_eq!(s.tasks(), 1, "并发同一 request-id 只能建出一条任务");

    let conn = rusqlite::Connection::open(
        s.root.join(".agent-team").join("state").join("team.db"),
    )
    .unwrap();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM idempotency WHERE result_json <> ''", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1, "幂等表里应只有一条落地记录");
}

#[test]
fn gc_clears_stale_keys() {
    let s = Sandbox::new("gc");
    s.json("human", &["--request-id", "old", "task", "create", "旧任务", "--role", "backend"]);

    let db = s.root.join(".agent-team").join("state").join("team.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("UPDATE idempotency SET created_at = created_at - 864000", []).unwrap();
    drop(conn);

    let v = s.json("human", &["gc"]);
    assert_eq!(v["data"]["removed"].as_i64().unwrap(), 1);
    assert_eq!(v["data"]["remaining"].as_i64().unwrap(), 0);

    // 清掉之后同一个 request-id 可以重新使用
    let again = s.json(
        "human",
        &["--request-id", "old", "task", "create", "旧任务再来一次", "--role", "backend"],
    );
    assert_eq!(again["data"]["task"]["code"].as_str().unwrap(), "TASK-002");
}

#[test]
fn read_commands_ignore_request_id() {
    let s = Sandbox::new("read");
    let a = s.json("human", &["--request-id", "x", "task", "list"]);
    let b = s.json("human", &["--request-id", "x", "task", "list"]);
    assert_eq!(a["data"]["tasks"].as_array().unwrap().len(), 0);
    assert_eq!(b["data"]["tasks"].as_array().unwrap().len(), 0);
    assert!(b["data"].get("replayed").is_none(), "查询命令不该走幂等回放");
}