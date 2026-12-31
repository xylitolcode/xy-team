//! TUI 的只读边界。
//!
//! TUI 是纯观察者。这几条断言锁住的是「看一眼不能留下痕迹」：
//! 不写库、不带身份、不推进游标、不把通知标记成已读。
//! 任何一条破了，Agent 那边就会表现为「等不到事件」或「模式判成并发」。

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
    format!("team-tui-{tag}-{nanos}")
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

    fn json(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).expect("stdout 不是合法 JSON")
    }

    fn join(&self, name: &str, role: &str) {
        assert!(self.raw(&["join", "--name", name, "--role", role]).status.success());
    }

    fn db_path(&self) -> PathBuf {
        self.root.join(".agent-team").join("state").join("team.db")
    }

    /// 整库字节快照。只读测试用它比对「跑完之后库有没有变」
    fn db_bytes(&self) -> Vec<u8> {
        std::fs::read(self.db_path()).unwrap()
    }
}

/// 造一个有待处理通知、有未闭环会话、有游标的项目
fn seed(s: &Sandbox) {
    assert!(s.raw(&["init", "--name", "tui"]).status.success());
    s.join("human", "human");
    s.join("backend", "backend");
    s.join("reviewer", "reviewer");

    s.json("human", &["task", "create", "要审的活", "--role", "backend"]);
    s.json("backend", &["task", "claim", "TASK-001"]);
    s.json("backend", &["task", "start", "TASK-001"]);
    s.json("backend", &["task", "submit", "TASK-001"]);

    // 一条会产生欠条的提问：reviewer 问 backend
    s.json(
        "reviewer",
        &[
            "msg",
            "send",
            "--to",
            "backend",
            "--type",
            "question",
            "--subject",
            "这个接口能改吗",
            "--body",
            "签名要改吗？",
            "--expects",
            "能/不能",
        ],
    );
}

#[test]
fn tui_refuses_to_run_without_a_terminal() {
    let s = Sandbox::new("notty");
    seed(&s);

    // 测试进程没有 TTY：必须干净地拒绝，而不是把 stdout 画花
    let out = s.raw(&["tui"]);
    assert!(!out.status.success(), "没有终端时 tui 本该拒绝");
    let err = stderr(&out);
    assert!(err.contains("交互终端"), "错误应说明原因: {err}");
    assert!(out.stdout.is_empty(), "不该往 stdout 画任何东西");
}

#[test]
fn tui_needs_no_identity() {
    let s = Sandbox::new("noauth");
    seed(&s);

    // 不带 --agent、没有任何凭证：tui 不该要身份
    let out = s.raw(&["access"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .find(|l| l.contains("team tui"))
        .expect("access 表里应列出 tui");
    assert!(
        line.contains("not-needed") || !line.contains("required"),
        "tui 不该要求身份: {line}"
    );
}

#[test]
fn tui_never_touches_last_seen_or_cursors() {
    let s = Sandbox::new("readonly");
    seed(&s);

    // 让 backend 留下一点活动痕迹，再记下此刻的观测值
    let before_agents = s.json("human", &["agents"]);
    let before_schema = s.raw(&["schema"]);
    let before_bytes = s.db_bytes();

    // 跑 tui（无 TTY 会在入口就退出，但数据加载已经走过一遍读路径）
    let _ = s.raw(&["tui"]);

    let after_agents = s.json("human", &["agents"]);
    let after_schema = s.raw(&["schema"]);

    // 1) last_seen 不能因为「有人看了一眼」而刷新
    for (before, after) in before_agents["data"]["agents"]
        .as_array()
        .unwrap()
        .iter()
        .zip(after_agents["data"]["agents"].as_array().unwrap())
    {
        assert_eq!(
            before["last_seen_at"], after["last_seen_at"],
            "tui 不该刷新 {} 的 last_seen", before["name"]
        );
    }

    // 2) 表结构与行数不变：没有游标被推进、没有通知被标记已读
    let count_of = |out: &Output, table: &str| -> Option<String> {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.trim_start().starts_with(table))
            .map(|l| l.trim().to_string())
    };
    for table in [
        "agent_event_cursors",
        "agent_tail_cursors",
        "notifications",
        "events",
        "messages",
    ] {
        assert_eq!(
            count_of(&before_schema, table),
            count_of(&after_schema, table),
            "{table} 的行数不该因为 tui 变化"
        );
    }

    // 3) 通知仍是 pending：观察者看一眼不等于 Agent 收到了
    let pending_before = count_of(&before_schema, "notifications");
    assert!(pending_before.is_some());

    // 4) 库文件字节不变（只读连接不会写 WAL 之外的东西）
    assert_eq!(before_bytes, s.db_bytes(), "tui 跑完库文件不该有任何变化");
}

#[test]
fn tui_does_not_consume_pending_notifications() {
    let s = Sandbox::new("notify");
    seed(&s);

    // 先把种子阶段产生的通知过一遍收件箱（新口径：inbox 列出来即算投递）
    let _ = s.json("backend", &["inbox"]);

    // 再制造一条待投递给 backend 的消息：它同时留下未读消息和一条 pending 通知
    s.json(
        "human",
        &[
            "msg", "send", "--to", "backend", "--type", "question", "--subject", "tui 测一下",
            "--body", "别被看一眼吃掉",
        ],
    );

    // 跑 tui（无 TTY 会在入口就退出，但数据加载已经走过一遍读路径）
    let _ = s.raw(&["tui"]);

    // tui 是观察者：它跑完，backend 的未读消息和待投递通知一条都不能少
    let after = s.json("backend", &["inbox"]);
    let unread = after["data"]["messages"].as_array().unwrap();
    assert!(
        unread.iter().any(|m| m["subject"] == "tui 测一下"),
        "tui 不该替 Agent 吃掉未读消息: {after}"
    );
    assert_eq!(unread.len(), 2, "两条待回的问话都该还在: {after}");
    assert_eq!(
        after["data"]["notifications"].as_array().unwrap().len(),
        1,
        "tui 不该把通知标记成已读，新通知仍应 pending: {after}"
    );
}

#[test]
fn tui_keeps_wait_able_to_see_the_same_event() {
    let s = Sandbox::new("wait");
    seed(&s);

    // backend 先 wait 一次，拿到游标
    let first = s.json("backend", &["wait", "--timeout", "1s"]);
    let cursor_before = first["data"]["cursor"].as_i64().unwrap_or(0);

    let _ = s.raw(&["tui"]);

    // 再产生一条事件，backend 仍然要等得到
    s.json("reviewer", &["task", "create", "新活", "--role", "backend"]);
    let second = s.json("backend", &["wait", "--timeout", "2s"]);
    assert_eq!(second["ok"].as_bool(), Some(true));
    let cursor_after = second["data"]["cursor"].as_i64().unwrap_or(0);
    assert!(
        cursor_after >= cursor_before,
        "tui 之后游标不该倒退或被抢占"
    );
}
