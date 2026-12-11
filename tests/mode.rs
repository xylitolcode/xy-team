//! 工作模式：默认 auto 现算、锁定只改默认值、永远不拦命令。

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
    format!("team-mode-{tag}-{nanos}")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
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

    fn fail(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        serde_json::from_slice(&out.stderr).unwrap_or(Value::Null)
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

    fn review_mode(&self, agent: &str, code: &str) -> String {
        let v = self.json(agent, &["task", "show", code]);
        v["data"]["task"]["review_mode"].as_str().unwrap().to_string()
    }
}

#[test]
fn mode_defaults_to_auto_and_detects_others() {
    let s = Sandbox::new("auto");
    s.join("human", "human");

    // 只有自己：现算成单人，新任务默认自己验
    let v = s.json("human", &["mode"]);
    assert_eq!(v["data"]["stored"].as_str().unwrap(), "auto");
    assert_eq!(v["data"]["effective"].as_str().unwrap(), "solo");
    assert_eq!(v["data"]["review_default"].as_str().unwrap(), "self");

    let code = s.task("human", "单人活", None);
    assert_eq!(s.review_mode("human", &code), "self");

    // 有人加入并开工：auto 现算成并发，默认值跟着回到 cross
    s.join("backend", "backend");
    let shared = s.task("human", "一起干", Some("backend"));
    s.json("backend", &["task", "claim", &shared]);
    s.json("backend", &["task", "start", &shared]);

    let v = s.json("human", &["mode"]);
    assert_eq!(v["data"]["effective"].as_str().unwrap(), "concurrent");
    assert_eq!(v["data"]["review_default"].as_str().unwrap(), "cross");
    let evidence = v["data"]["evidence"].as_array().unwrap();
    assert!(
        evidence.iter().any(|e| e.as_str().unwrap().contains("backend")),
        "判据里应写明是谁在动: {evidence:?}"
    );

    let second = s.task("human", "并发活", None);
    assert_eq!(s.review_mode("human", &second), "cross");
}

#[test]
fn mode_lock_only_changes_defaults_never_blocks() {
    let s = Sandbox::new("lock");
    s.join("human", "human");
    s.join("backend", "backend");

    // 锁定 solo：软约束，别人照样能加入、能认领
    let v = s.json("human", &["mode", "set", "solo", "--reason", "这轮只有我"]);
    assert_eq!(v["data"]["stored"].as_str().unwrap(), "solo");
    assert_eq!(v["data"]["previous"].as_str().unwrap(), "auto");
    assert!(v["data"]["event_id"].as_i64().unwrap() > 0);

    let code = s.task("backend", "别人照干", None);
    assert!(s.json("backend", &["task", "claim", &code])["ok"].as_bool().unwrap());
    assert_eq!(s.review_mode("backend", &code), "self");

    // 观测和锁定冲突：给提示，但不拒绝写命令
    let v = s.json("human", &["mode"]);
    assert!(
        v["data"]["hint"].as_str().unwrap().contains("solo"),
        "锁了 solo 却有别人在动，应给出提示"
    );
    assert!(s.json("human", &["task", "create", "照建不误"])["ok"].as_bool().unwrap());

    // 事件流留痕，谁改的、改成什么、为什么
    let events = s.json("human", &["event", "list", "--type", "PROJECT_MODE_CHANGED"]);
    let rows = events["data"]["events"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["payload"]["to"].as_str().unwrap(), "solo");
    assert_eq!(rows[0]["payload"]["reason"].as_str().unwrap(), "这轮只有我");

    // 交回 auto 后重新现算
    let v = s.json("human", &["mode", "set", "auto"]);
    assert_eq!(v["data"]["stored"].as_str().unwrap(), "auto");
    assert_eq!(v["data"]["effective"].as_str().unwrap(), "concurrent");

    // 非法值拒绝
    let err = s.fail("human", &["mode", "set", "solo-mode"]);
    assert_eq!(err["error"]["code"].as_str().unwrap(), "USAGE_ERROR");
}

#[test]
fn sequential_mode_comes_from_a_pending_handoff() {
    let s = Sandbox::new("handoff");
    s.join("human", "human");
    s.join("backend", "backend");

    let code = s.task("backend", "交棒活", None);
    s.json("backend", &["task", "claim", &code]);
    s.json("backend", &["task", "start", &code]);
    s.json(
        "backend",
        &[
            "msg", "send", "--to", "human", "--type", "handoff", "--task", &code,
            "--body", "做到哪：接口写完了。下一步：接 refresh token。未决：错误码。坑：PIT-001。",
        ],
    );

    // `human` 眼里：有人手上有卡 → 并发；他自己没有别人在动的情况由后端进程模拟不了，
    // 这里只确认交接被识别进判据
    let v = s.json("human", &["mode"]);
    let evidence = v["data"]["evidence"].as_array().unwrap();
    assert!(
        evidence.iter().any(|e| e.as_str().unwrap().contains("交接")),
        "待处理的 handoff 应进判据: {evidence:?}"
    );
}
