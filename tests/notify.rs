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
    format!("team-notify-{tag}-{nanos}")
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

    fn ok(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    fn text(&self, agent: &str, args: &[&str]) -> String {
        let mut full = vec!["--agent", agent];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        stdout(&out)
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
fn every_command_carries_unseen_notifications_exactly_once() {
    let s = Sandbox::new("tail");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");

    s.ok("老金", &["msg", "send", "--to", "阿毛", "--type", "question", "--subject", "字段命名", "--body", "snake_case?"]);

    // 收件人跑一条普通命令，末尾该带出这条消息
    let out = s.text("阿毛", &["task", "list"]);
    assert!(out.contains("📬 新通知"), "末尾没有通知段: {out}");
    assert!(out.contains("MSG-001"), "没带出消息编号: {out}");
    assert!(out.contains("字段命名"), "没带出标题: {out}");
    assert!(out.contains("→ 阿毛"), "没写清收件人: {out}");

    // 再跑一条：同样的东西不该重复念
    let again = s.text("阿毛", &["task", "list"]);
    assert!(!again.contains("📬 新通知"), "通知被重复带出: {again}");

    // 发件人自己不该收到自己那条
    let sender = s.text("老金", &["task", "list"]);
    assert!(!sender.contains("MSG-001"), "自己发的消息不该回到自己尾巴: {sender}");
}

#[test]
fn json_output_stays_clean_of_the_tail() {
    let s = Sandbox::new("tail-json");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");
    s.ok("老金", &["msg", "send", "--to", "阿毛", "--type", "question", "--subject", "x", "--body", "y"]);

    let out = s.raw(&["--agent", "阿毛", "--format", "json", "task", "list"]);
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("JSON 输出被污染了");
    assert_eq!(v["ok"], true);
    assert!(v["data"].get("notices").is_none(), "JSON 不该塞尾巴");
}

#[test]
fn wait_accepts_the_sender_name_not_just_the_id() {
    let s = Sandbox::new("wait-from");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");
    s.ok("老金", &["msg", "send", "--to", "阿毛", "--type", "question", "--subject", "联调", "--body", "?"]);

    // 按名字等：以前直接把名字塞进 from_agent(UUID) 比较，永远超时
    let out = s.raw(&["--agent", "阿毛", "wait", "--timeout", "3s", "--from", "老金"]);
    assert!(out.status.success(), "按名字等不到消息: {}", stderr(&out));
    assert!(stdout(&out).contains("MSG-001"), "{}", stdout(&out));

    // 不存在的名字要报 AGENT_NOT_FOUND，而不是干等到超时
    let out = s.raw(&["--agent", "阿毛", "--format", "json", "wait", "--timeout", "1s", "--from", "查无此人"]);
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    assert_eq!(v["error"]["code"], "AGENT_NOT_FOUND");
}

#[test]
fn wait_prints_task_status_transitions_in_plain_words() {
    let s = Sandbox::new("wait-task");
    s.join("老金", "backend");
    s.join("阿毛", "backend");

    let created = s.ok("老金", &["task", "create", "联调", "--role", "backend"]);
    let code = created["data"]["task"]["code"].as_str().unwrap().to_string();

    // 阿毛是参与者：任务状态一变就该看到 from → to
    s.ok("阿毛", &["task", "join", &code]);
    // 先把等待游标推到当前最新事件，免得等到建卡那一条
    let events = s.ok("阿毛", &["event", "list", "--since", "0", "--limit", "200"]);
    let cursor = events["data"]["events"]
        .as_array()
        .and_then(|items| items.last())
        .and_then(|item| item["id"].as_i64())
        .expect("事件流为空");

    s.ok("老金", &["task", "claim", &code]);

    let out = s.raw(&[
        "--agent", "阿毛", "wait", "--timeout", "3s", "--task", &code, "--from-cursor",
        &cursor.to_string(),
    ]);
    assert!(out.status.success(), "没等到状态变化: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains(&code), "没写任务编号: {text}");
    assert!(text.contains("available → claimed"), "没写状态迁移: {text}");
    assert!(text.contains("认领"), "没写人话动词: {text}");
}

#[test]
fn follow_requires_text_output() {
    let s = Sandbox::new("follow");
    s.join("老金", "backend");

    let out = s.raw(&["--agent", "老金", "--format", "json", "wait", "--follow", "--timeout", "1s"]);
    assert!(!out.status.success(), "--follow 不该支持 JSON");
    let v: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    assert_eq!(v["error"]["code"], "USAGE_ERROR");
    assert!(v["error"]["message"].as_str().unwrap().contains("follow"));
}