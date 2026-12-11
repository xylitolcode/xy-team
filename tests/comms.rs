//! 沟通闭环：欠条重放、拒绝、线程聚合、角色寻址、互等检测。
//!
//! 这组测试盯的是一件事：**Agent 不需要记得回来收消息**。
//! 它跑的任意一条命令，尾巴都得把还没闭环的事重新念一遍。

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
    format!("team-comms-{tag}-{nanos}")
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

    fn init(&self, name: &str) {
        assert!(self.raw(&["init", "--name", name]).status.success());
    }

    fn join(&self, name: &str, role: &str) {
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }

    fn text(&self, agent: &str, args: &[&str]) -> String {
        let mut full = vec!["--agent", agent];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        String::from_utf8_lossy(&out.stdout).to_string()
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

    /// 发消息的通用封装：正文不能为空，测试里统一给一句占位
    fn send(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["msg", "send", "--body", "见正文"];
        full.extend_from_slice(args);
        self.json(agent, &full)
    }
}

#[test]
fn debt_is_replayed_on_every_command_until_replied() {
    let s = Sandbox::new("replay");
    s.init("comms");
    s.join("human", "human");
    s.join("backend", "backend");

    s.send(
        "human",
        &[
            "--to", "backend", "--type", "question", "--subject", "接口字段",
            "--expects", "字段名和类型",
        ],
    );

    // 一条完全无关的命令，也得把欠条顶出来 —— 这就是「不靠自觉」的地方
    let out = s.text("backend", &["task", "list"]);
    assert!(out.contains("等你回"), "无关命令应重放欠条:\n{out}");
    assert!(out.contains("MSG-001"), "欠条应带消息编号:\n{out}");
    assert!(out.contains("他要：字段名和类型"), "欠条应带 expects:\n{out}");

    // ack 只是「我看见了」，不解除欠条
    s.json("backend", &["msg", "ack", "MSG-001"]);
    let out = s.text("backend", &["task", "list"]);
    assert!(out.contains("等你回"), "ack 不该解除欠条:\n{out}");

    // 回复才算闭环
    s.json("backend", &["msg", "reply", "MSG-001", "--body", "user_id: int64"]);
    let out = s.text("backend", &["task", "list"]);
    assert!(!out.contains("等你回"), "回复后欠条应消失:\n{out}");
}

#[test]
fn ack_does_not_set_closed_at() {
    let s = Sandbox::new("ack");
    s.init("comms");
    s.join("human", "human");
    s.join("backend", "backend");

    s.send("human", &["--to", "backend", "--subject", "看下这个"]);
    let acked = s.json("backend", &["msg", "ack", "MSG-001"]);
    assert_eq!(acked["data"]["message"]["status"].as_str(), Some("acknowledged"));
    assert!(
        acked["data"]["message"]["closed_at"].is_null(),
        "已读不等于结案，closed_at 必须继续为空"
    );
}

#[test]
fn decline_needs_reason_and_closes_the_thread() {
    let s = Sandbox::new("decline");
    s.init("comms");
    s.join("human", "human");
    s.join("backend", "backend");

    s.send("human", &["--to", "backend", "--subject", "改下部署脚本"]);

    // 不给理由就是拒绝不了：沉默和拒绝必须能区分开
    let out = s.raw(&["--agent", "backend", "msg", "decline", "MSG-001"]);
    assert!(!out.status.success(), "拒绝必须带 --reason");

    let declined = s.json(
        "backend",
        &["msg", "decline", "MSG-001", "--reason", "这块归 ops，不在我的范围"],
    );
    assert_eq!(declined["data"]["message"]["status"].as_str(), Some("closed"));
    assert!(declined["data"]["message"]["closed_at"].is_number(), "拒绝即结案");
    assert_eq!(
        declined["data"]["message"]["decline_reason"].as_str(),
        Some("这块归 ops，不在我的范围")
    );

    // 双方都不再欠着
    assert!(!s.text("backend", &["task", "list"]).contains("等你回"));
    assert!(!s.text("human", &["task", "list"]).contains("你在等"));
}

#[test]
fn reply_quiets_the_thread_but_keeps_the_root() {
    let s = Sandbox::new("thread");
    s.init("comms");
    s.join("human", "human");
    s.join("backend", "backend");

    s.send("human", &["--to", "backend", "--subject", "方案选型"]);

    // 提问才产生欠条：一条 request 就是一张账
    let inbox = s.json("backend", &["inbox"]);
    let threads = inbox["data"]["open_threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1, "应有一条欠账: {inbox}");
    assert_eq!(threads[0]["role"].as_str(), Some("owed"));
    assert_eq!(threads[0]["reply_to"].as_str(), Some("MSG-001"));
    assert_eq!(threads[0]["peer"].as_str(), Some("human"));

    s.json("backend", &["msg", "reply", "MSG-001", "--body", "我倾向 B"]);

    // 回一句就把这条线静下来：response 不是提问，谁都不欠谁
    let inbox = s.json("human", &["inbox"]);
    assert!(
        inbox["data"]["open_threads"].as_array().unwrap().is_empty(),
        "被回答后不该再有欠账: {inbox}"
    );

    // 但线程结构留着：回复继承根，聚成一条
    let first = s.json("human", &["msg", "show", "MSG-001"]);
    let second = s.json("human", &["msg", "show", "MSG-002"]);
    assert_eq!(
        first["data"]["message"]["root_id"].as_str(),
        second["data"]["message"]["root_id"].as_str(),
        "回复必须继承线程根"
    );
    assert_eq!(
        second["data"]["message"]["root_id"].as_str(),
        first["data"]["message"]["id"].as_str(),
        "根消息自己就是线程根"
    );
}

#[test]
fn handoff_also_creates_a_debt() {
    let s = Sandbox::new("handoff");
    s.init("comms");
    s.join("human", "human");
    s.join("backend", "backend");

    s.send("human", &["--to", "backend", "--type", "handoff", "--subject", "接手登录接口"]);

    let out = s.text("backend", &["task", "list"]);
    assert!(out.contains("等你回"), "交接没人接就是欠账:\n{out}");
}

#[test]
fn role_addressing_skips_off_duty_agents() {
    let s = Sandbox::new("addr");
    s.init("comms");
    s.join("human", "human");
    s.join("r1", "reviewer");
    s.join("r2", "reviewer");

    s.json("r1", &["off", "--reason", "休假"]);

    let sent = s.send(
        "human",
        &["--to", "role:reviewer", "--type", "review", "--subject", "看下这段"],
    );
    assert_eq!(
        sent["data"]["message"]["to_name"].as_str(),
        Some("r2"),
        "应跳过下班的人:\n{sent}"
    );

    // r2 也下班就没人接了：明确失败并列出在岗名单，不许静默投递
    s.json("r2", &["off", "--reason", "也休假"]);
    let err = s.fail("human", &["msg", "send", "--body", "见正文", "--to", "role:reviewer", "--subject", "还有人吗"]);
    let text = err.to_string();
    assert!(text.contains("没有匹配的在岗 Agent"), "应明确报错: {text}");
    assert!(text.contains("在岗"), "应列出在岗名单: {text}");
}

#[test]
fn mutual_waiting_is_flagged_as_deadlock() {
    let s = Sandbox::new("deadlock");
    s.init("comms");
    s.join("human", "human");
    s.join("backend", "backend");

    s.send("human", &["--to", "backend", "--subject", "你先把接口定下来"]);
    s.send("backend", &["--to", "human", "--subject", "你先给字段清单"]);

    let out = s.text("human", &["task", "list"]);
    assert!(out.contains("互相在等"), "互等必须点出来:\n{out}");

    // 等待项要满 2 分钟才念，避免刚发完就被自己念一遍
    assert!(!out.contains("你在等"), "刚发出的事不该立刻算「在等」:\n{out}");
}

#[test]
fn send_warns_but_does_not_block_off_duty_recipient() {
    let s = Sandbox::new("offduty");
    s.init("comms");
    s.join("human", "human");
    s.join("backend", "backend");
    s.json("backend", &["off", "--reason", "今天收工"]);

    // 点名发给下班的人：不拦，但要说清实情
    let out = s.text("human", &["msg", "send", "--body", "见正文", "--to", "backend", "--subject", "明天看"]);
    assert!(out.contains("下班"), "应提示对方不在岗:\n{out}");
    assert!(out.contains("MSG-001"), "消息本身仍然要发出去:\n{out}");
}
