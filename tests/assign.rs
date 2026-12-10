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
    format!("team7-{tag}-{nanos}")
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
        s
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

    fn task(&self, agent: &str, title: &str, role: Option<&str>) -> String {
        let mut args = vec!["task", "create", title];
        if let Some(r) = role {
            args.push("--role");
            args.push(r);
        }
        let v = self.json(agent, &args);
        v["data"]["task"]["code"].as_str().unwrap().to_string()
    }

    fn notify_count(&self, agent: &str) -> i64 {
        let conn = rusqlite::Connection::open(
            self.root.join(".agent-team").join("state").join("team.db"),
        )
        .unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM notifications n JOIN agents a ON a.id = n.recipient WHERE a.name = ?1",
            rusqlite::params![agent],
            |r| r.get(0),
        )
        .unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn assign_puts_task_on_someone() {
    let s = Sandbox::new("assign");
    s.join("human", "human");
    s.join("backend", "backend");

    let code = s.task("human", "实现登录 API", Some("backend"));
    let before = s.notify_count("backend");

    let v = s.json("human", &["task", "assign", &code, "--to", "backend"]);
    let task = &v["data"]["task"];
    assert_eq!(task["status"].as_str().unwrap(), "claimed");
    assert_eq!(task["assignee_name"].as_str().unwrap(), "backend");
    assert_eq!(s.notify_count("backend"), before + 1, "被指派人应收到通知");

    // 被指派人接手就是正常的 start / submit
    let started = s.json("backend", &["task", "start", &code]);
    assert_eq!(started["data"]["task"]["status"].as_str().unwrap(), "in_progress");

    // 指派过的任务不再出现在可认领列表
    let available = s.json("backend", &["task", "available"]);
    assert_eq!(available["data"]["tasks"].as_array().unwrap().len(), 0);

    // 被指派人 inbox 里能看到
    let inbox = s.json("backend", &["inbox"]);
    assert_eq!(inbox["data"]["tasks"].as_array().unwrap().len(), 1);
}

#[test]
fn assign_requires_privilege() {
    let s = Sandbox::new("assign-perm");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let code = s.task("human", "实现登录 API", Some("backend"));

    // 普通 agent 不是创建者，不能指派
    let (exit, err) = s.fail("frontend", &["task", "assign", &code, "--to", "backend"]);
    assert_eq!(exit, Some(1));
    assert_eq!(err["error"]["code"].as_str().unwrap(), "PERMISSION_DENIED");

    // 创建者本人可以指派
    assert!(s.raw(&["--agent", "human", "task", "assign", &code, "--to", "backend"]).status.success());
}

#[test]
fn assign_checks_role_and_target() {
    let s = Sandbox::new("assign-role");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let code = s.task("human", "画页面", Some("frontend"));

    let (exit, err) = s.fail("human", &["task", "assign", &code, "--to", "backend"]);
    assert_eq!(exit, Some(1));
    assert_eq!(err["error"]["code"].as_str().unwrap(), "PERMISSION_DENIED");
    assert!(err["error"]["message"].as_str().unwrap().contains("frontend"), "{err}");

    let (exit, err) = s.fail("human", &["task", "assign", &code, "--to", "ghost"]);
    assert_eq!(exit, Some(1));
    assert_eq!(err["error"]["code"].as_str().unwrap(), "AGENT_NOT_FOUND");

    // 角色对得上就成
    assert!(s.raw(&["--agent", "human", "task", "assign", &code, "--to", "frontend"]).status.success());
}

#[test]
fn assign_can_reassign_claimed_task() {
    let s = Sandbox::new("assign-move");
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("worker", "backend");

    let code = s.task("human", "改数据库连接池", Some("backend"));
    s.json("backend", &["task", "claim", &code]);

    let v = s.json("human", &["task", "assign", &code, "--to", "worker"]);
    assert_eq!(v["data"]["task"]["assignee_name"].as_str().unwrap(), "worker");

    // 原负责人手上的活没了，他也收到通知
    let inbox = s.json("backend", &["inbox"]);
    assert_eq!(inbox["data"]["tasks"].as_array().unwrap().len(), 0);
    assert!(s.notify_count("backend") >= 2);

    // 原负责人不能继续操作
    let (_, err) = s.fail("backend", &["task", "start", &code]);
    assert_eq!(err["error"]["code"].as_str().unwrap(), "PERMISSION_DENIED");
}

#[test]
fn assign_rejects_finished_task() {
    let s = Sandbox::new("assign-done");
    s.join("human", "human");
    s.join("backend", "backend");

    let code = s.task("human", "跑完的任务", Some("backend"));
    s.json("backend", &["task", "claim", &code]);
    s.json("backend", &["task", "start", &code]);
    s.json("backend", &["task", "submit", &code]);
    s.json("human", &["task", "complete", &code]);

    let (exit, err) = s.fail("human", &["task", "assign", &code, "--to", "backend"]);
    assert_eq!(exit, Some(1));
    assert_eq!(err["error"]["code"].as_str().unwrap(), "TASK_STATE_INVALID");
}

#[test]
fn assign_is_idempotent_with_request_id() {
    let s = Sandbox::new("assign-idem");
    s.join("human", "human");
    s.join("backend", "backend");
    let code = s.task("human", "实现登录 API", Some("backend"));

    let first = s.json(
        "human",
        &["--request-id", "as-1", "task", "assign", &code, "--to", "backend"],
    );
    let second = s.json(
        "human",
        &["--request-id", "as-1", "task", "assign", &code, "--to", "backend"],
    );
    assert_eq!(
        first["data"]["task"]["assignee_name"].as_str().unwrap(),
        second["data"]["task"]["assignee_name"].as_str().unwrap()
    );
    assert!(second["data"]["replayed"].as_bool().unwrap_or(false), "应走幂等回放");

    let conn = rusqlite::Connection::open(
        s.root.join(".agent-team").join("state").join("team.db"),
    )
    .unwrap();
    let events: i64 = conn
        .query_row("SELECT COUNT(*) FROM events WHERE type = 'TASK_ASSIGNED'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(events, 1, "重复指派不得写两条事件");
}