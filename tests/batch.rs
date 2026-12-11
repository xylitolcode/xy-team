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
    format!("team-batch-{tag}-{nanos}")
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
        s.join("老金", "backend");
        s.join("阿毛", "frontend");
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

    fn ok(&self, agent: &str, args: &[&str]) -> Value {
        let out = self.run(agent, args);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    fn run(&self, agent: &str, args: &[&str]) -> Output {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        self.raw(&full)
    }

    fn text(&self, agent: &str, args: &[&str]) -> String {
        let mut full = vec!["--agent", agent];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        stdout(&out)
    }

    /// 文本模式跑一遍，不看退出码（失败也要拿到输出）
    fn text_any(&self, agent: &str, args: &[&str]) -> (bool, String) {
        let mut full = vec!["--agent", agent];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        (out.status.success(), format!("{}{}", stdout(&out), stderr(&out)))
    }

    fn join(&self, name: &str, role: &str) {
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn batch_runs_every_segment_in_order() {
    let s = Sandbox::new("ok");
    let out = s.text(
        "阿毛",
        &["batch", "task create 空态页 --role frontend | task claim TASK-001 | task start TASK-001"],
    );
    assert!(out.contains("[1/3] task create 空态页 --role frontend"), "{out}");
    assert!(out.contains("[3/3] task start TASK-001"), "{out}");
    assert!(out.contains("──────────"), "段与段之间要有分隔线: {out}");
    assert!(out.contains("开始执行"), "第三段没真跑: {out}");

    let show = s.ok("阿毛", &["task", "show", "TASK-001"]);
    assert_eq!(show["data"]["task"]["status"].as_str().unwrap(), "in_progress");
}

#[test]
fn batch_stops_at_first_failure_by_default() {
    let s = Sandbox::new("stop");
    s.ok("阿毛", &["task", "create", "第一张"]);
    let (success, text) = s.text_any(
        "阿毛",
        &["batch", "task claim TASK-001 | task start TASK-404 | task create 不该被建"],
    );
    assert!(!success, "有段失败就该是非零退出码");
    assert!(text.contains("停在 [2]"), "{text}");
    // 第三段没跑：列表里只有一张卡
    let list = s.ok("阿毛", &["task", "list"]);
    assert_eq!(list["data"]["tasks"].as_array().unwrap().len(), 1);
}

#[test]
fn batch_keep_going_runs_the_rest() {
    let s = Sandbox::new("keep");
    s.ok("阿毛", &["task", "create", "第一张"]);
    let (success, text) = s.text_any(
        "阿毛",
        &["batch", "--keep-going", "task start TASK-404 | task create 照样建"],
    );
    assert!(!success, "有失败仍要报非零");
    assert!(text.contains("[2/2] task create 照样建"), "{text}");
    assert!(text.contains("有 1 条失败"), "{text}");
    let list = s.ok("阿毛", &["task", "list"]);
    assert_eq!(list["data"]["tasks"].as_array().unwrap().len(), 2);
}

#[test]
fn batch_carries_identity_and_makes_request_ids_unique() {
    let s = Sandbox::new("idem");
    s.ok("阿毛", &["task", "create", "第一张"]);
    let first = s.ok(
        "阿毛",
        &["--request-id", "R1", "batch", "task claim TASK-001 | task start TASK-001"],
    );
    assert_eq!(first["data"]["failed"].as_u64().unwrap(), 0);
    assert_eq!(first["data"]["total"].as_u64().unwrap(), 2);

    // 同一串重放：两段都应命中各自的幂等键，而不是互相顶掉
    let again = s.ok(
        "阿毛",
        &["--request-id", "R1", "batch", "task claim TASK-001 | task start TASK-001"],
    );
    let results = again["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["data"]["replayed"].as_bool(), Some(true));
    assert_eq!(results[1]["data"]["replayed"].as_bool(), Some(true));
}

#[test]
fn batch_splits_on_pipe_inside_quotes() {
    let s = Sandbox::new("quote");
    s.ok("老金", &["task", "create", "一张卡"]);
    let out = s.text(
        "老金",
        &["batch", "msg send --to 阿毛 --subject 字段 --body \"a|b 不是分隔符\" | task list"],
    );
    assert!(out.contains("[2/2] task list"), "{out}");
    let inbox = s.ok("阿毛", &["msg", "list"]);
    let body = inbox["data"]["messages"][0]["body"].as_str().unwrap();
    assert_eq!(body, "a|b 不是分隔符");
}

#[test]
fn batch_rejects_nested_batch() {
    let s = Sandbox::new("nested");
    let (success, text) = s.text_any("阿毛", &["batch", "batch \"task list\""]);
    assert!(!success);
    assert!(text.contains("不能再套"), "{text}");
}

#[test]
fn batch_json_reports_each_segment() {
    let s = Sandbox::new("json");
    s.ok("阿毛", &["task", "create", "一张卡"]);
    // 有一段失败 → 退出码非零，但 stdout 仍是完整 JSON
    let out = s.run("阿毛", &["batch", "task list | task show TASK-999"]);
    assert!(!out.status.success());
    let value: Value = serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON");
    assert_eq!(value["data"]["total"].as_u64().unwrap(), 2);
    assert_eq!(value["data"]["failed"].as_u64().unwrap(), 1);
    let results = value["data"]["results"].as_array().unwrap();
    assert_eq!(results[0]["ok"].as_bool(), Some(true));
    assert_eq!(results[1]["ok"].as_bool(), Some(false));
    assert_eq!(results[1]["error"]["code"].as_str(), Some("TASK_NOT_FOUND"));
}