use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    format!("team3-{tag}-{nanos}")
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

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_team"));
        c.current_dir(&self.root)
            .env("LOCALAPPDATA", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env_remove("TEAM_AGENT_ID");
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
        let out = self.raw(&["join", "--name", name, "--role", role]);
        assert!(out.status.success(), "join {name} 失败: {}", stderr(&out));
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.root.join(".agent-team").join("state").join("team.db"))
            .unwrap()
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

fn send(s: &Sandbox, from: &str, to: &str, subject: &str) -> String {
    let v = s.json(
        from,
        &["msg", "send", "--to", to, "--type", "request", "--subject", subject, "--body", "帮我看看接口"],
    );
    at(&v, &["data", "message", "code"]).as_str().unwrap().to_string()
}

// ---------------------------------------------------------------- 用例

#[test]
fn message_verdict_and_reply_state_machine() {
    let s = Sandbox::new("mverdict");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    // 审查消息带结论：机器可读，不用让对端去 body 里猜
    let v = s.json(
        "backend",
        &[
            "msg", "send", "--to", "frontend", "--type", "review", "--subject", "看一下",
            "--body", "改了两处", "--verdict", "approved",
        ],
    );
    assert_eq!(at(&v, &["data", "message", "verdict"]).as_str().unwrap(), "approved");
    assert_eq!(at(&v, &["data", "message", "code"]).as_str().unwrap(), "MSG-001");

    // 非法结论直接拒，别存进去当自由文本
    let (exit, err) = s.fail(
        "backend",
        &["msg", "send", "--to", "frontend", "--subject", "x", "--body", "y", "--verdict", "lgtm"],
    );
    assert_eq!(exit, Some(2));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "USAGE_ERROR");

    // 回复即已读：原消息不该还挂 pending
    let reply = s.json(
        "frontend",
        &["msg", "reply", "MSG-001", "--body", "还得改一处", "--verdict", "changes_requested"],
    );
    assert_eq!(at(&reply, &["data", "message", "verdict"]).as_str().unwrap(), "changes_requested");

    let list = s.json("backend", &["msg", "list"]);
    let messages = at(&list, &["data", "messages"]).as_array().unwrap();
    let original = messages.iter().find(|m| m["code"] == "MSG-001").unwrap();
    assert_eq!(original["status"].as_str().unwrap(), "acknowledged", "回复之后原消息应是已读");

    // 已解决的会话不再接受回复，要接着说就新发一条
    s.json("backend", &["msg", "resolve", "MSG-001"]);
    let (exit, err) = s.fail("frontend", &["msg", "reply", "MSG-001", "--body", "还有一个问题"]);
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "MESSAGE_STATE_INVALID");
}

#[test]
fn message_send_list_and_fields() {
    let s = Sandbox::new("msg");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let task = at(&s.json("backend", &["task", "create", "实现登录 API", "--role", "backend"]), &["data", "task", "code"])
        .as_str()
        .unwrap()
        .to_string();

    let v = s.json(
        "backend",
        &[
            "msg", "send", "--to", "frontend", "--type", "request", "--task", &task,
            "--subject", "接口约定", "--body", "字段用 snake_case",
        ],
    );
    let msg = at(&v, &["data", "message"]);
    assert_eq!(at(msg, &["code"]).as_str().unwrap(), "MSG-001");
    assert_eq!(at(msg, &["type"]).as_str().unwrap(), "request");
    assert_eq!(at(msg, &["status"]).as_str().unwrap(), "pending");
    assert_eq!(at(msg, &["to_name"]).as_str().unwrap(), "frontend");
    assert_eq!(at(msg, &["task_code"]).as_str().unwrap(), task);

    // 收件方只能看到 1 条未读，发件方看到同一条但不算未读
    let unread = s.json("frontend", &["msg", "list", "--unread"]);
    assert_eq!(at(&unread, &["data", "messages"]).as_array().unwrap().len(), 1);
    let mine = s.json("backend", &["msg", "list", "--unread"]);
    assert_eq!(at(&mine, &["data", "messages"]).as_array().unwrap().len(), 0);
    let all = s.json("backend", &["msg", "list"]);
    assert_eq!(at(&all, &["data", "messages"]).as_array().unwrap().len(), 1);

    // 编号连续
    assert_eq!(send(&s, "frontend", "backend", "收到"), "MSG-002");
}

#[test]
fn message_reply_ack_resolve() {
    let s = Sandbox::new("mstate");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let code = send(&s, "backend", "frontend", "接口约定");

    let reply = s.json(
        "frontend",
        &["msg", "reply", &code, "--body", "同意，明天给"],
    );
    let reply_msg = at(&reply, &["data", "message"]);
    assert_eq!(at(reply_msg, &["code"]).as_str().unwrap(), "MSG-002");
    assert_eq!(at(reply_msg, &["from_name"]).as_str().unwrap(), "frontend");
    assert_eq!(at(reply_msg, &["to_name"]).as_str().unwrap(), "backend");
    assert_eq!(at(reply_msg, &["type"]).as_str().unwrap(), "response");
    assert!(!at(reply_msg, &["parent_id"]).is_null());

    // 原消息记下回复时间
    let original = s.json("backend", &["msg", "list"]);
    let first = &at(&original, &["data", "messages"]).as_array().unwrap()[1];
    assert!(!at(first, &["replied_at"]).is_null(), "原消息应记录回复时间");

    // 只有收件人能 ack
    let (exit, err) = s.fail("backend", &["msg", "ack", &code]);
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "PERMISSION_DENIED");

    let acked = s.json("frontend", &["msg", "ack", &code]);
    assert_eq!(at(&acked, &["data", "message", "status"]).as_str().unwrap(), "acknowledged");

    let resolved = s.json("backend", &["msg", "resolve", &code]);
    assert_eq!(at(&resolved, &["data", "message", "status"]).as_str().unwrap(), "resolved");

    // 已经 resolved 再 resolve 应被拒
    let (_, err) = s.fail("backend", &["msg", "resolve", &code]);
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "MESSAGE_STATE_INVALID");
}

#[test]
fn message_rejects_bad_target_and_type() {
    let s = Sandbox::new("mbad");
    s.join("backend", "backend");

    let (exit, err) = s.fail(
        "backend",
        &["msg", "send", "--to", "ghost", "--subject", "x", "--body", "y"],
    );
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "AGENT_NOT_FOUND");

    let (exit, err) = s.fail(
        "backend",
        &["msg", "send", "--to", "backend", "--subject", "x", "--body", "y"],
    );
    assert_eq!(exit, Some(2));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "USAGE_ERROR");

    s.join("frontend", "frontend");
    let (exit, err) = s.fail(
        "backend",
        &["msg", "send", "--to", "frontend", "--type", "乱写", "--body", "y"],
    );
    assert_eq!(exit, Some(2));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "USAGE_ERROR");

    let (exit, err) = s.fail("backend", &["msg", "ack", "MSG-999"]);
    assert_eq!(exit, Some(1));
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "MESSAGE_NOT_FOUND");
}

#[test]
fn wait_returns_on_message_and_advances_cursor() {
    let s = Sandbox::new("wait");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let child = s
        .cmd()
        .args([
            "--agent", "frontend", "--format", "json",
            "wait", "--timeout", "20s", "--interval", "100ms",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 wait 失败");

    std::thread::sleep(Duration::from_millis(600));
    send(&s, "backend", "frontend", "接口约定");

    let out = child.wait_with_output().expect("wait 进程异常");
    assert!(
        out.status.success(),
        "wait 应正常返回: {} / {}",
        String::from_utf8_lossy(&out.stdout),
        stderr(&out)
    );

    let v: Value = serde_json::from_slice(&out.stdout).expect("wait 输出不是 JSON");
    assert_eq!(at(&v, &["data", "event", "type"]).as_str().unwrap(), "MESSAGE_CREATED");

    // 游标已推进到该事件
    let db = s.db();
    let cursor: i64 = db
        .query_row(
            "SELECT c.last_event_id FROM agent_event_cursors c
             JOIN agents a ON a.id = c.agent_id WHERE a.name = 'frontend'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cursor, at(&v, &["data", "cursor"]).as_i64().unwrap());

    // 没有新事件时，同一个 wait 应超时退出码 2
    let out = s.raw(&[
        "--agent", "frontend", "--format", "json", "wait", "--timeout", "1s", "--interval", "100ms",
    ]);
    assert_eq!(out.status.code(), Some(2), "超时应返回 2");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(at(&err, &["error", "code"]).as_str().unwrap(), "TIMEOUT");
}

#[test]
fn wait_filters_by_task_and_sender() {
    let s = Sandbox::new("wfilter");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let task = at(
        &s.json("frontend", &["task", "create", "写页面", "--role", "backend"]),
        &["data", "task", "code"],
    )
    .as_str()
    .unwrap()
    .to_string();

    // 任务创建事件只通知 role 匹配的人；frontend 不该被 --from backend 命中
    let out = s.raw(&[
        "--agent", "frontend", "wait", "--timeout", "1s", "--interval", "100ms", "--from", "backend",
    ]);
    assert_eq!(out.status.code(), Some(2), "不该命中别人的任务事件");

    // 按任务过滤：frontend 从没读过事件，第一次 wait 会先吃到历史事件（离线补偿）
    let out = s.raw(&[
        "--agent", "frontend", "--format", "json", "wait",
        "--timeout", "5s", "--interval", "100ms", "--task", &task,
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(at(&v, &["data", "event", "type"]).as_str().unwrap(), "TASK_CREATED");

    // 游标已到位，再等就该是新事件了：由 backend 认领触发
    let child = s
        .cmd()
        .args([
            "--agent", "frontend", "--format", "json", "wait",
            "--timeout", "20s", "--interval", "100ms", "--task", &task,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(600));
    s.json("backend", &["task", "claim", &task]);

    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(at(&v, &["data", "event", "type"]).as_str().unwrap(), "TASK_CLAIMED");
}

#[test]
fn event_list_reads_history_without_touching_cursor() {
    let s = Sandbox::new("events");
    s.join("backend", "backend");
    s.join("frontend", "frontend");
    send(&s, "backend", "frontend", "接口约定");

    let v = s.json("frontend", &["event", "list"]);
    let events = at(&v, &["data", "events"]).as_array().unwrap();
    assert!(events.len() >= 3, "事件数不对: {events:?}");
    assert_eq!(events.last().unwrap()["type"].as_str().unwrap(), "MESSAGE_CREATED");
    // 没读过事件，游标仍是 0
    assert_eq!(at(&v, &["data", "cursor"]).as_i64().unwrap(), 0);

    let only = s.json("frontend", &["event", "list", "--type", "MESSAGE_CREATED"]);
    assert_eq!(at(&only, &["data", "events"]).as_array().unwrap().len(), 1);

    let none = s.json("frontend", &["event", "list", "--since", "999"]);
    assert_eq!(at(&none, &["data", "events"]).as_array().unwrap().len(), 0);
}

#[test]
fn wait_survives_concurrent_writers() {
    let s = Sandbox::new("wrace");
    s.join("backend", "backend");
    s.join("frontend", "frontend");

    let child = s
        .cmd()
        .args([
            "--agent", "frontend", "--format", "json", "wait",
            "--timeout", "20s", "--interval", "50ms",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    std::thread::sleep(Duration::from_millis(300));
    // 制造连续写入：任务增删 + 多条消息
    for i in 0..5 {
        let subject = format!("第 {i} 条");
        send(&s, "backend", "frontend", &subject);
    }

    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(at(&v, &["data", "event", "type"]).as_str().unwrap(), "MESSAGE_CREATED");

    // 剩下的事件仍在库里，可以继续读
    let rest = s.json("frontend", &["msg", "list", "--unread"]);
    assert_eq!(at(&rest, &["data", "messages"]).as_array().unwrap().len(), 5);
}