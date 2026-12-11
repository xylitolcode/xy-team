//! 上下班：显式声明「不接活」，与 status / offline 正交。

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
    format!("team-duty-{tag}-{nanos}")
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
        Self { root, home }
    }

    fn init(&self, name: &str) {
        assert!(self.raw(&["init", "--name", name]).status.success());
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
        assert!(!out.status.success(), "命令 {args:?} 本该失败");
        serde_json::from_slice(&out.stderr).unwrap_or(Value::Null)
    }

    fn join(&self, name: &str, role: &str) {
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }

    fn task(&self, agent: &str, title: &str) -> String {
        let v = self.json(agent, &["task", "create", title]);
        v["data"]["task"]["code"].as_str().unwrap().to_string()
    }

    fn agent_status(&self, viewer: &str, name: &str) -> Value {
        let v = self.json(viewer, &["agents"]);
        v["data"]["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"].as_str() == Some(name))
            .cloned()
            .expect("名单里应有这个 Agent")
    }
}

#[test]
fn off_blocks_assignment_until_back_on_duty() {
    let s = Sandbox::new("assign");
    s.init("duty");
    s.join("human", "human");
    s.join("backend", "backend");

    let v = s.json("backend", &["off", "--reason", "今天收工"]);
    assert_eq!(v["data"]["off_duty"].as_bool(), Some(true));
    assert_eq!(v["data"]["reason"].as_str(), Some("今天收工"));
    assert!(v["data"]["event_id"].as_i64().unwrap() > 0);

    // 状态是 off，不是 offline：意愿优先于观测
    let agent = s.agent_status("human", "backend");
    assert_eq!(agent["status"].as_str(), Some("off"));
    assert_eq!(agent["off_duty"].as_bool(), Some(true));
    assert_eq!(agent["off_duty_reason"].as_str(), Some("今天收工"));

    let code = s.task("human", "登录接口");
    let err = s.fail("human", &["task", "assign", &code, "--to", "backend"]);
    assert_eq!(err["error"]["code"].as_str(), Some("AGENT_OFF_DUTY"));
    assert!(err["error"]["message"].as_str().unwrap().contains("今天收工"));

    // 卡没派出去
    let v = s.json("human", &["task", "show", &code]);
    assert_eq!(v["data"]["task"]["status"].as_str(), Some("available"));

    // --force 是明说的例外：派，但等人上班
    let v = s.json("human", &["task", "assign", &code, "--to", "backend", "--force"]);
    assert_eq!(v["data"]["task"]["assignee_name"].as_str(), Some("backend"));

    // 上班后恢复 normale 指派
    s.json("backend", &["on"]);
    let second = s.task("human", "第二张");
    let v = s.json("human", &["task", "assign", &second, "--to", "backend"]);
    assert_eq!(v["data"]["task"]["assignee_name"].as_str(), Some("backend"));
}

#[test]
fn off_and_on_are_idempotent_and_single_event() {
    let s = Sandbox::new("events");
    s.init("duty");
    s.join("human", "human");

    let first = s.json("human", &["off"]);
    assert!(first["data"]["event_id"].as_i64().unwrap() > 0);

    let again = s.json("human", &["off"]);
    assert_eq!(again["data"]["changed"].as_bool(), Some(false));
    assert!(again["data"]["event_id"].is_null());

    let off_events = s.json("human", &["event", "list", "--type", "AGENT_OFF_DUTY"]);
    assert_eq!(off_events["data"]["events"].as_array().unwrap().len(), 1);

    let back = s.json("human", &["on"]);
    assert_eq!(back["data"]["off_duty"].as_bool(), Some(false));
    // 干净人身上没有卡，不该报还有活
    assert_eq!(back["data"]["open_tasks"].as_i64(), Some(0));

    let again = s.json("human", &["on"]);
    assert_eq!(again["data"]["changed"].as_bool(), Some(false));

    let on_events = s.json("human", &["event", "list", "--type", "AGENT_ON_DUTY"]);
    assert_eq!(on_events["data"]["events"].as_array().unwrap().len(), 1);

    // 回来就是普通 idle，不是 off 也不是 offline
    let agent = s.agent_status("human", "human");
    assert_eq!(agent["status"].as_str(), Some("idle"));
    assert_eq!(agent["off_duty"].as_bool(), Some(false));
}

#[test]
fn off_agent_stops_counting_as_concurrent_evidence() {
    let s = Sandbox::new("mode");
    s.init("duty");
    s.join("human", "human");
    s.join("backend", "backend");

    // 同事刚跑过命令：按并发处理
    let v = s.json("human", &["mode"]);
    assert_eq!(v["data"]["effective"].as_str(), Some("concurrent"));

    s.json("backend", &["off", "--reason", "收工"]);
    let v = s.json("human", &["mode"]);
    assert_eq!(v["data"]["effective"].as_str(), Some("solo"));
    assert_eq!(v["data"]["review_default"].as_str(), Some("self"));

    // 下班的人手上握着没交的卡：仍然是并发证据，但要注明人已下班，
    // 好让接手的人先看交接再动那些文件
    let code = s.task("human", "半截的活");
    s.json("human", &["task", "assign", &code, "--to", "backend", "--force"]);
    let v = s.json("human", &["mode"]);
    assert_eq!(v["data"]["effective"].as_str(), Some("concurrent"));
    let evidence = v["data"]["evidence"].as_array().unwrap();
    assert!(
        evidence.iter().any(|e| e.as_str().unwrap().contains("已下班")),
        "证据里应标出人已下班: {evidence:?}"
    );
}

#[test]
fn duty_survives_snapshot_roundtrip() {
    let source = Sandbox::new("snap-src");
    source.init("src");
    source.join("human", "human");
    source.join("backend", "backend");
    source.json("backend", &["off", "--reason", "休假两天"]);

    let snapshot = source.root.join("snap.json");
    let out = source.raw(&["export", "--out", snapshot.to_str().unwrap()]);
    assert!(out.status.success(), "导出失败: {}", stderr(&out));

    let target = Sandbox::new("snap-dst");
    target.init("dst");
    target.join("human", "human");
    let out = target.raw(&["import", "--in", snapshot.to_str().unwrap(), "--force"]);
    assert!(out.status.success(), "导入失败: {}", stderr(&out));

    let agent = target.agent_status("human", "backend");
    assert_eq!(agent["off_duty"].as_bool(), Some(true), "下班状态应随快照走");
    assert_eq!(agent["off_duty_reason"].as_str(), Some("休假两天"));
}

#[test]
fn board_shows_off_and_render_check_stays_quiet() {
    let s = Sandbox::new("board");
    s.init("duty");
    s.join("human", "human");
    s.join("backend", "backend");
    s.json("backend", &["off", "--reason", "收工"]);

    // 写命令已经重算过看板
    let board = std::fs::read_to_string(s.root.join("TASKS.md")).unwrap();
    assert!(board.contains("| off |"), "看板应显示 off 状态:\n{board}");

    // off 是稳定值（不像 offline 会随时间推导变化），check 不该喊过期
    let v = s.json("human", &["render", "--check"]);
    assert_eq!(v["data"]["up_to_date"].as_bool(), Some(true));
}
