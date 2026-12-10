use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------- 脚手架

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

fn unique(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("team-{tag}-{nanos}")
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(unique(tag));
        let root = base.join("project");
        let home = base.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let sandbox = Self { root, home };
        let out = sandbox.raw(&["init", "--name", "sandbox"]);
        assert!(out.status.success(), "init 失败: {}", stderr(&out));
        sandbox
    }

    fn raw(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_team"))
            .args(args)
            .current_dir(&self.root)
            .env("LOCALAPPDATA", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env_remove("TEAM_AGENT_ID")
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
        let out = self.raw(&["join", "--name", name, "--role", role]);
        assert!(out.status.success(), "join {name} 失败: {}", stderr(&out));
    }

    fn project_id(&self) -> String {
        self.json("backend", &["whoami"])["data"]["project"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn credential_dir(&self) -> PathBuf {
        self.home
            .join("agent-team")
            .join("credentials")
            .join(self.project_id())
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    let mut cur = v;
    for key in path {
        cur = &cur[*key];
    }
    cur
}

fn task_status(v: &Value) -> String {
    at(v, &["data", "task", "status"]).as_str().unwrap().to_string()
}

fn new_task(s: &Sandbox, agent: &str, args: &[&str]) -> String {
    let v = s.json(agent, args);
    at(&v, &["data", "task", "code"]).as_str().unwrap().to_string()
}

// ---------------------------------------------------------------- 用例

#[test]
fn join_issues_credential_file() {
    let s = Sandbox::new("join");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let dir = s.credential_dir();
    assert!(dir.join("backend.token").is_file(), "缺少 backend 凭证");
    assert!(dir.join("frontend.token").is_file(), "缺少 frontend 凭证");

    let a = std::fs::read_to_string(dir.join("backend.token")).unwrap();
    let b = std::fs::read_to_string(dir.join("frontend.token")).unwrap();
    assert_ne!(a, b, "两个 Agent 不能共用同一份凭证");
    assert!(!a.contains("backend"), "凭证里不该出现身份名");
}

#[test]
fn forged_credential_is_rejected() {
    let s = Sandbox::new("forge");
    s.join("backend", "backend");
    let dir = s.credential_dir();

    std::fs::write(dir.join("backend.token"), "deadbeef".repeat(8)).unwrap();

    let out = s.raw(&["--agent", "backend", "whoami"]);
    assert_eq!(out.status.code(), Some(4), "应返回 AUTH_FAILED(4)");
    assert!(stderr(&out).contains("不匹配"), "{}", stderr(&out));

    let out = s.raw(&["join", "--name", "backend", "--rotate"]);
    assert!(out.status.success(), "rotate 失败: {}", stderr(&out));
    let out = s.raw(&["--agent", "backend", "whoami"]);
    assert!(out.status.success(), "rotate 后仍失败: {}", stderr(&out));
}

#[test]
fn rejoin_does_not_rotate_silently() {
    let s = Sandbox::new("rejoin");
    s.join("backend", "backend");
    let token_file = s.credential_dir().join("backend.token");
    let before = std::fs::read_to_string(&token_file).unwrap();

    s.join("backend", "backend");
    let after = std::fs::read_to_string(&token_file).unwrap();
    assert_eq!(before, after, "重复 join 不应换发凭证");
}

#[test]
fn full_task_lifecycle() {
    let s = Sandbox::new("lifecycle");
    s.join("backend", "backend");

    let code = new_task(
        &s,
        "backend",
        &["task", "create", "实现登录 API", "--role", "backend", "--priority", "high"],
    );
    assert_eq!(code, "TASK-001");

    let available = s.json("backend", &["task", "available"]);
    assert_eq!(at(&available, &["data", "tasks"]).as_array().unwrap().len(), 1);

    let claimed = s.json("backend", &["task", "claim", code.as_str()]);
    assert_eq!(task_status(&claimed), "claimed");
    assert_eq!(
        at(&claimed, &["data", "task", "assignee_name"]).as_str().unwrap(),
        "backend"
    );

    let started = s.json("backend", &["task", "start", code.as_str()]);
    assert_eq!(task_status(&started), "in_progress");

    let blocked = s.json("backend", &["task", "block", code.as_str(), "--reason", "等数据库结构"]);
    assert_eq!(task_status(&blocked), "blocked");
    assert_eq!(
        at(&blocked, &["data", "task", "block_reason"]).as_str().unwrap(),
        "等数据库结构"
    );

    s.json("backend", &["task", "start", code.as_str()]);
    let submitted = s.json("backend", &["task", "submit", code.as_str()]);
    assert_eq!(task_status(&submitted), "submitted");
    assert!(!at(&submitted, &["data", "task", "submitted_at"]).is_null());

    let reviewing = s.json("backend", &["task", "review", code.as_str()]);
    assert_eq!(task_status(&reviewing), "reviewing");

    let done = s.json("backend", &["task", "complete", code.as_str()]);
    assert_eq!(task_status(&done), "completed");

    let (exit, err) = s.fail("backend", &["task", "submit", code.as_str()]);
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "TASK_STATE_INVALID");
}

#[test]
fn reject_sends_task_back_to_work() {
    let s = Sandbox::new("reject");
    s.join("backend", "backend");

    let code = new_task(&s, "backend", &["task", "create", "写文档", "--role", "backend"]);
    let c = code.as_str();

    s.json("backend", &["task", "claim", c]);
    s.json("backend", &["task", "start", c]);
    s.json("backend", &["task", "submit", c]);
    s.json("backend", &["task", "review", c]);

    let rejected = s.json("backend", &["task", "reject", c, "--reason", "缺少错误码分支"]);
    assert_eq!(task_status(&rejected), "in_progress");
    assert!(
        at(&rejected, &["data", "task", "submitted_at"]).is_null(),
        "打回后应清空提交时间"
    );
}

#[test]
fn role_and_ownership_are_enforced() {
    let s = Sandbox::new("perm");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let code = new_task(&s, "backend", &["task", "create", "实现登录 API", "--role", "backend"]);
    let c = code.as_str();

    let (exit, err) = s.fail("frontend", &["task", "claim", c]);
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "PERMISSION_DENIED");

    let visible = s.json("frontend", &["task", "available"]);
    assert_eq!(at(&visible, &["data", "tasks"]).as_array().unwrap().len(), 0);

    s.json("backend", &["task", "claim", c]);

    let (_, err) = s.fail("frontend", &["task", "submit", c]);
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "PERMISSION_DENIED");

    s.json("backend", &["task", "start", c]);
    s.json("backend", &["task", "submit", c]);
    let (_, err) = s.fail("frontend", &["task", "complete", c]);
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "PERMISSION_DENIED");
}

#[test]
fn counters_never_collide() {
    let s = Sandbox::new("counters");
    s.join("backend", "backend");

    let mut codes = Vec::new();
    for i in 0..5 {
        let title = format!("任务 {i}");
        codes.push(new_task(&s, "backend", &["task", "create", title.as_str()]));
    }
    let mut sorted = codes.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 5, "出现重复编号: {codes:?}");
    assert_eq!(codes[0], "TASK-001");
    assert_eq!(codes[4], "TASK-005");
}

#[test]
fn concurrent_claim_has_exactly_one_winner() {
    let s = Sandbox::new("race");
    let agents: Vec<String> = (1..=6).map(|i| format!("worker-{i}")).collect();
    for name in &agents {
        s.join(name, "backend");
    }

    let code = new_task(&s, "worker-1", &["task", "create", "抢我", "--role", "backend"]);
    let root = Arc::new(s.root.clone());
    let home = Arc::new(s.home.clone());

    let mut handles = Vec::new();
    for name in agents.iter() {
        let name = name.clone();
        let code = code.clone();
        let root = Arc::clone(&root);
        let home = Arc::clone(&home);
        handles.push(std::thread::spawn(move || {
            Command::new(env!("CARGO_BIN_EXE_team"))
                .args(["--agent", &name, "--format", "json", "task", "claim", &code])
                .current_dir(&*root)
                .env("LOCALAPPDATA", &*home)
                .env("XDG_DATA_HOME", &*home)
                .env_remove("TEAM_AGENT_ID")
                .output()
                .expect("并发 claim 执行失败")
                .status
                .success()
        }));
    }

    let wins = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|ok| *ok)
        .count();
    assert_eq!(wins, 1, "并发认领必须恰好一个成功，实际 {wins}");

    // 库里最终只有一个负责人
    let conn = rusqlite::Connection::open(s.root.join(".agent-team").join("state").join("team.db")).unwrap();
    let assignees: i64 = conn
        .query_row("SELECT COUNT(DISTINCT assignee) FROM tasks WHERE assignee IS NOT NULL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(assignees, 1);
}

#[test]
fn events_and_notifications_land_together() {
    let s = Sandbox::new("events");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let code = new_task(&s, "backend", &["task", "create", "跨角色任务", "--role", "frontend"]);

    let db = s.root.join(".agent-team").join("state").join("team.db");
    let conn = rusqlite::Connection::open(db).unwrap();

    let event_types: Vec<String> = conn
        .prepare("SELECT type FROM events ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(event_types, vec!["AGENT_JOINED", "AGENT_JOINED", "TASK_CREATED"]);

    let notified: i64 = conn
        .query_row("SELECT COUNT(*) FROM notifications", [], |r| r.get(0))
        .unwrap();
    assert_eq!(notified, 1, "应为 frontend 生成一条通知");

    s.json("frontend", &["task", "claim", code.as_str()]);
    let claimed: i64 = conn
        .query_row("SELECT COUNT(*) FROM events WHERE type='TASK_CLAIMED'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(claimed, 1);
}
#[test]
fn agent_status_change_is_recorded_once_per_transition() {
    let s = Sandbox::new("agent-status");
    s.join("backend", "backend");
    let code = new_task(&s, "backend", &["task", "create", "写迁移", "--role", "backend"]);

    s.json("backend", &["task", "claim", code.as_str()]);
    s.json("backend", &["task", "start", code.as_str()]);

    let listed = s.json("backend", &["event", "list", "--type", "AGENT_STATUS_CHANGED"]);
    let events = at(&listed, &["data", "events"]).as_array().unwrap();
    assert_eq!(events.len(), 1, "claim 与 start 同为 working，只该记一次");

    let payload = &events[0]["payload"];
    assert_eq!(payload["from"], "idle");
    assert_eq!(payload["to"], "working");

    // submit 回到 idle：状态真的变了，才有第二条
    s.json("backend", &["task", "submit", code.as_str()]);
    let listed = s.json("backend", &["event", "list", "--type", "AGENT_STATUS_CHANGED"]);
    let events = at(&listed, &["data", "events"]).as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["payload"]["to"], "idle");
}