use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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

/// 写事件会摸唤醒文件，wait 不必等满一个 interval
#[test]
fn wake_file_shortens_the_wait() {
    let s = Sandbox::new("wake");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");

    // interval 给到 5s：没有唤醒的话这条消息要等到下一个轮询周期才可能被看见
    let child = Command::new(env!("CARGO_BIN_EXE_team"))
        .args(["--agent", "阿毛", "--format", "json", "wait", "--timeout", "10s", "--interval", "5s"])
        .current_dir(&s.root)
        .env("LOCALAPPDATA", &s.home)
        .env("XDG_DATA_HOME", &s.home)
        .env_remove("TEAM_AGENT_ID")
        .env_remove("TEAM_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 wait 失败");

    let start = Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(400));
    s.ok("老金", &["msg", "send", "--to", "阿毛", "--type", "request", "--subject", "联调", "--body", "?"]);

    let out = child.wait_with_output().expect("wait 进程异常");
    let elapsed = start.elapsed();
    assert!(out.status.success(), "没等到消息: {}", stderr(&out));
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "唤醒没起作用，等了 {elapsed:?}（interval 是 5s）"
    );

    assert!(
        s.root.join(".agent-team").join("state").join("wake").exists(),
        "写事件应该留下唤醒文件"
    );
}

/// 过滤条件各记各的游标：盯一个任务，不该把别的消息吃掉
#[test]
fn filtered_wait_does_not_swallow_other_events() {
    let s = Sandbox::new("cursor-split");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");

    // 先有一条发给阿毛的消息，后面再有一件跟阿毛无关的任务事
    s.ok("老金", &["msg", "send", "--to", "阿毛", "--type", "request", "--subject", "字段命名", "--body", "snake_case"]);
    let created = s.ok("老金", &["task", "create", "写页面", "--role", "backend"]);
    let code = created["data"]["task"]["code"].as_str().unwrap().to_string();

    // 阿毛盯这个任务，能等到建卡
    let out = s.raw(&["--agent", "阿毛", "wait", "--timeout", "3s", "--task", &code]);
    assert!(out.status.success(), "没等到建卡: {}", stderr(&out));
    assert!(stdout(&out).contains(&code), "{}", stdout(&out));

    // 关键：那条消息仍然在。共用一个游标时它已经被这一跳跳过，这里只会超时
    let out = s.raw(&["--agent", "阿毛", "--format", "json", "wait", "--timeout", "3s"]);
    assert!(out.status.success(), "消息被过滤等待吃掉了: {}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["event"]["type"], "MESSAGE_CREATED");
    assert_eq!(v["data"]["filter_key"], "", "不过滤该落在空键上");
}

/// 尾巴带出来就算投递过：收件箱不该再说一遍
#[test]
fn delivered_notifications_leave_the_inbox() {
    let s = Sandbox::new("ack");
    s.join("老金", "backend");
    s.join("阿毛", "frontend");

    s.ok("老金", &["msg", "send", "--to", "阿毛", "--type", "request", "--subject", "接口", "--body", "?"]);

    let out = s.text("阿毛", &["task", "list"]);
    assert!(out.contains("📬 新通知"), "尾巴没带出通知: {out}");

    let v = s.ok("阿毛", &["inbox"]);
    assert_eq!(
        v["data"]["notifications"].as_array().unwrap().len(),
        0,
        "已经带出来过的通知还留在未处理里"
    );
    assert!(
        !v["data"]["recent_events"].as_array().unwrap().is_empty(),
        "最近事件是历史流水，不该跟着被抹掉"
    );
}