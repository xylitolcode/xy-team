//! 需求 1：任务是一等公民——可修改、有版本号、有快照、有字数上限。
//! 需求 2：互锁（死锁）检测——成环当场拒并计数，互等按阈值升级为告警，只报不自动解。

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
    format!("team-ver-{tag}-{nanos}")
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

    /// 文本输出（不传 --format json）
    fn text(&self, agent: &str, args: &[&str]) -> String {
        let mut full = vec!["--agent", agent];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(out.status.success(), "命令 {args:?} 失败: {}", stderr(&out));
        stdout(&out)
    }

    fn err(&self, agent: &str, args: &[&str]) -> String {
        self.err_value(agent, args)["error"]["code"]
            .as_str()
            .unwrap_or("<none>")
            .to_string()
    }

    fn err_value(&self, agent: &str, args: &[&str]) -> Value {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(!out.status.success(), "命令 {args:?} 本该失败却成功了: {}", stdout(&out));
        serde_json::from_slice(&out.stderr).unwrap_or(Value::Null)
    }

    fn join(&self, name: &str, role: &str) {
        assert!(
            self.raw(&["join", "--name", name, "--role", role]).status.success(),
            "join {name} 失败"
        );
    }

    fn task(&self, agent: &str, title: &str, extra: &[&str]) -> String {
        let mut args = vec!["task", "create", title];
        args.extend_from_slice(extra);
        self.ok(agent, &args)["data"]["task"]["code"].as_str().unwrap().to_string()
    }

    fn count(&self, sql: &str) -> i64 {
        let path = self.root.join(".agent-team").join("state").join("team.db");
        let conn = rusqlite::Connection::open(path).expect("打不开库");
        conn.query_row(sql, [], |r| r.get(0)).expect("SQL 查询失败")
    }

    fn set_config(&self, from: &str, to: &str) {
        let path = self.root.join(".agent-team").join("config.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains(from), "配置里找不到 `{from}`:\n{raw}");
        std::fs::write(&path, raw.replace(from, to)).unwrap();
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

// ---------------------------------------------------------------- 需求 1：版本快照

#[test]
fn update_bumps_version_and_history_keeps_every_snapshot() {
    let s = Sandbox::new("update");
    s.join("阿毛", "backend");
    let code = s.task("阿毛", "旧标题", &["--priority", "normal", "--description", "旧描述"]);
    assert_eq!(code, "TASK-001");

    // 建卡即 v1：历史里第一条就是建卡
    let hist = s.ok("阿毛", &["task", "history", &code]);
    assert_eq!(hist["data"]["task"]["version"], 1);
    let versions = hist["data"]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0]["version"], 1);
    assert_eq!(versions[0]["reason"], "建卡");
    assert_eq!(versions[0]["snapshot"]["title"], "旧标题");

    // 改两个字段：理由必填、版本 +1、提示变了什么
    let v = s.ok(
        "阿毛",
        &[
            "task", "update", &code,
            "--reason", "用户要求换成新口径",
            "--title", "新标题",
            "--priority", "high",
            "--accept", "回归通过",
            "--accept", "差异为 0",
        ],
    );
    assert_eq!(v["data"]["task"]["version"], 2);
    assert_eq!(v["data"]["task"]["title"], "新标题");
    assert_eq!(v["data"]["task"]["priority"], "high");
    let changes = v["data"]["changes"].as_array().unwrap();
    let fields: Vec<&str> = changes.iter().map(|c| c["field"].as_str().unwrap()).collect();
    assert_eq!(fields, vec!["title", "acceptance", "priority"]);
    // 文本输出给出一行前后对比
    let text = s.text("阿毛", &["task", "update", &code, "--priority", "urgent", "--reason", "加急"]);
    assert!(text.contains("TASK-001 → v3"), "应显示版本跳变: {text}");
    assert!(text.contains("priority high → urgent"), "应显示字段前后值: {text}");
    assert!(text.contains("理由：加急"), "应显示理由: {text}");

    // show 里能看到版本号
    let show = s.text("阿毛", &["task", "show", &code]);
    assert!(show.contains("版本 v3"), "show 应显示版本号: {show}");

    // 历史列表 + 看某一版快照
    let hist = s.ok("阿毛", &["task", "history", &code]);
    let versions = hist["data"]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 3);
    assert_eq!(versions[1]["reason"], "用户要求换成新口径");
    let changed: Vec<&str> = versions[1]["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert!(changed.contains(&"title") && changed.contains(&"priority") && changed.contains(&"acceptance"));
    assert_eq!(versions[2]["reason"], "加急");
    assert_eq!(versions[2]["snapshot"]["priority"], "urgent");

    let old = s.ok("阿毛", &["task", "history", &code, "--version", "1"]);
    assert_eq!(old["data"]["version"]["snapshot"]["title"], "旧标题");
    assert_eq!(old["data"]["version"]["snapshot"]["priority"], "normal");
    assert_eq!(old["data"]["version"]["snapshot"]["acceptance"].as_array().unwrap().len(), 0);

    // 看一个不存在的版本：报错而不是空白
    assert_eq!(s.err("阿毛", &["task", "history", &code, "--version", "9"]), "USAGE_ERROR");

    // append 也升版本、写快照（what 即理由）
    let v = s.ok("阿毛", &["task", "append", &code, "--what", "第二轮：把导出按钮改二级"]);
    assert_eq!(v["data"]["task"]["version"], 4);
    assert_eq!(v["data"]["task"]["round"], 2);
    let hist = s.ok("阿毛", &["task", "history", &code]);
    let versions = hist["data"]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 4);
    assert_eq!(versions[3]["version"], 4);
    assert_eq!(versions[3]["reason"], "第二轮：把导出按钮改二级");
    assert_eq!(versions[3]["snapshot"]["round"], 2);
    assert_eq!(versions[2]["snapshot"]["title"], "新标题");
}

#[test]
fn update_needs_reason_real_change_and_right_person() {
    let s = Sandbox::new("update-guard");
    s.join("阿毛", "backend");
    s.join("小美", "frontend");
    s.join("老金", "human");
    let code = s.task("阿毛", "标题", &["--priority", "normal"]);

    // 理由必填且不能为空
    assert_eq!(
        s.err("阿毛", &["task", "update", &code, "--priority", "high", "--reason", "  "]),
        "USAGE_ERROR"
    );
    // 无实际变化：拒绝
    assert_eq!(
        s.err("阿毛", &["task", "update", &code, "--priority", "normal", "--reason", "没改"]),
        "USAGE_ERROR"
    );
    assert_eq!(
        s.err("阿毛", &["task", "update", &code, "--reason", "什么都没传"]),
        "USAGE_ERROR"
    );

    // 不相干的人不能改
    assert_eq!(
        s.err("小美", &["task", "update", &code, "--priority", "high", "--reason", "我想改"]),
        "PERMISSION_DENIED"
    );

    // 主理人 / human 可以改
    s.ok("老金", &["steward", "take"]);
    let v = s.ok("老金", &["task", "update", &code, "--role", "backend", "--reason", "明确角色"]);
    assert_eq!(v["data"]["task"]["version"], 2);
    assert_eq!(v["data"]["task"]["role"], "backend");

    // 验收中拒绝改；完成后提示走 append
    s.ok("阿毛", &["task", "claim", &code]);
    s.ok("阿毛", &["task", "start", &code]);
    s.ok("阿毛", &["task", "submit", &code]);
    assert_eq!(
        s.err("阿毛", &["task", "update", &code, "--priority", "high", "--reason", "验收时想改"]),
        "TASK_STATE_INVALID"
    );
    s.ok("阿毛", &["task", "review", &code]);
    s.ok("老金", &["task", "complete", &code]);
    let e = s.err_value("阿毛", &["task", "update", &code, "--priority", "high", "--reason", "完成后再改"]);
    assert_eq!(e["error"]["code"], "TASK_STATE_INVALID");
    assert!(e["error"]["message"].as_str().unwrap().contains("append"), "应提示走 append: {e}");
}

#[test]
fn content_has_character_limits() {
    let s = Sandbox::new("limits");
    s.join("阿毛", "backend");

    let long_title = "标".repeat(41);
    assert_eq!(s.err("阿毛", &["task", "create", &long_title]), "USAGE_ERROR");
    let long_desc = "描".repeat(501);
    assert_eq!(s.err("阿毛", &["task", "create", "标题", "--description", &long_desc]), "USAGE_ERROR");
    let long_item = "验".repeat(101);
    assert_eq!(s.err("阿毛", &["task", "create", "标题", "--accept", &long_item]), "USAGE_ERROR");
    let mut nine = vec!["task", "create", "标题"];
    let items: Vec<String> = (0..9).map(|i| format!("--accept=a{i}")).collect();
    for it in &items {
        nine.push(it);
    }
    assert_eq!(s.err("阿毛", &nine), "USAGE_ERROR");
    assert_eq!(s.err("阿毛", &["task", "create", "标题", "--accept", "  "]), "USAGE_ERROR");

    // 恰好到上限可以通过
    let edge_title = "标".repeat(40);
    let edge_desc = "描".repeat(500);
    let edge_item = "验".repeat(100);
    let code = s.task("阿毛", &edge_title, &["--description", &edge_desc, "--accept", &edge_item]);

    // update 同样受限
    let long_reason = "由".repeat(201);
    assert_eq!(
        s.err("阿毛", &["task", "update", &code, "--priority", "high", "--reason", &long_reason]),
        "USAGE_ERROR"
    );
    let sixty = "改".repeat(41);
    assert_eq!(
        s.err("阿毛", &["task", "update", &code, "--title", &sixty, "--reason", "改标题"]),
        "USAGE_ERROR"
    );
    // 报错文案要说清超了多少、上限多少
    let e = s.err_value("阿毛", &["task", "create", &long_title]);
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(msg.contains("41") && msg.contains("40"), "超限文案应说明字数与上限: {msg}");
}

// ---------------------------------------------------------------- 需求 2：防死锁

#[test]
fn dependency_cycle_is_refused_with_escalation_and_counted() {
    let s = Sandbox::new("cycle");
    s.join("阿毛", "backend");
    s.join("老金", "human");
    s.ok("老金", &["steward", "take"]);
    let a = s.task("阿毛", "A", &[]);
    let b = s.task("阿毛", "B", &[]);
    s.ok("阿毛", &["task", "depend", &b, &a]);

    // 第一次成环：当场拒；文案要说清环、给出路，且禁止推脱话术
    let e = s.err_value("阿毛", &["task", "depend", &a, &b]);
    assert_eq!(e["error"]["code"], "DEPENDENCY_CYCLE");
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(msg.contains(&format!("{b} → {a}")), "应带环路径: {msg}");
    assert!(msg.contains("主理人"), "应引导找主理人裁决: {msg}");
    assert!(msg.contains("禁止「让对方先完成、自己再来」"), "应点名禁止推脱话术: {msg}");
    // 环本身不落库
    assert_eq!(s.count("SELECT COUNT(*) FROM task_dependencies"), 1);
    // 尝试留了事件
    assert_eq!(
        s.count("SELECT COUNT(*) FROM events WHERE type = 'DEPENDENCY_CYCLE_BLOCKED'"),
        1
    );
    // 第一次还没到阈值（默认 2 次）
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 0);

    // 第二次同一对：达阈值，升级为 DEADLOCK_WARNING 并在错误里带出
    let e = s.err_value("阿毛", &["task", "depend", &a, &b]);
    assert_eq!(e["error"]["code"], "DEPENDENCY_CYCLE");
    assert!(e["error"]["details"]["deadlock_warning"].is_object(), "应带出互锁告警: {e}");
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 1);
    // 通知了创建者与主理人
    assert!(s.count(
        "SELECT COUNT(*) FROM notifications n JOIN events ev ON ev.id = n.event_id
          WHERE ev.type = 'DEADLOCK_WARNING' AND n.recipient = (SELECT id FROM agents WHERE name = '阿毛')"
    ) >= 1);
    assert!(s.count(
        "SELECT COUNT(*) FROM notifications n JOIN events ev ON ev.id = n.event_id
          WHERE ev.type = 'DEADLOCK_WARNING' AND n.recipient = (SELECT id FROM agents WHERE name = '老金')"
    ) >= 1);

    // 第三次：告警只发一次，但错误里仍带出当前告警
    let e = s.err_value("阿毛", &["task", "depend", &a, &b]);
    assert!(e["error"]["details"]["deadlock_warning"].is_object());
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 1);

    // board 上能看到互锁告警
    let board = s.text("老金", &["board"]);
    assert!(board.contains("⚠ 互锁"), "board 异常段应展示互锁告警: {board}");
    assert!(board.contains(&a) && board.contains(&b), "应标明当事两张卡: {board}");
}

#[test]
fn blocked_pair_references_warn_and_escalate_with_advice() {
    let s = Sandbox::new("blocked-pair");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.join("小美", "frontend");
    s.ok("老金", &["steward", "take"]);

    let a = s.task("阿毛", "后端卡", &["--role", "backend"]);
    let b = s.task("小美", "前端卡", &["--role", "frontend"]);
    s.ok("阿毛", &["task", "claim", &a]);
    s.ok("阿毛", &["task", "start", &a]);
    s.ok("小美", &["task", "claim", &b]);
    s.ok("小美", &["task", "start", &b]);

    // block 提了别的任务号却没登记依赖：给出 depend 提示（不自动登记）
    let out = s.text("阿毛", &["task", "block", &a, "--reason", &format!("等 {b} 的接口字段")]);
    assert!(out.contains("没有登记对它的依赖"), "应提示未登记依赖: {out}");
    assert!(out.contains(&format!("team task depend {a} {b}")), "应给出 depend 命令: {out}");
    assert_eq!(
        s.count(&format!("SELECT COUNT(*) FROM task_dependencies WHERE task_id = (SELECT id FROM tasks WHERE code = '{a}')")),
        0,
        "只提示，不能自动登记依赖"
    );
    s.ok("小美", &["task", "block", &b, "--reason", &format!("等 {a} 的契约")]);

    // 第一次 tick：还没到阈值（默认 2 次 / 10 分钟）
    let first = s.ok("老金", &["tick"]);
    assert_eq!(first["data"]["deadlocks"].as_array().unwrap().len(), 0);
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 0);

    // 第二次 tick：达阈值 → 告警
    let t = s.text("老金", &["tick"]);
    assert!(t.contains("互锁告警 1 对"), "tick 应报互锁告警: {t}");
    assert!(t.contains(&format!("{a} ↔ {b}")), "应指出这对任务: {t}");
    assert!(t.contains("双向阻塞"), "应说明信号类型: {t}");
    assert!(t.contains("禁止「让对方先完成、自己再来」"), "应写明禁止话术: {t}");
    assert!(t.contains("主理人"), "应引导找主理人裁决: {t}");
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 1);
    // 当事双方 + 主理人都收到通知
    for who in ["阿毛", "小美", "老金"] {
        assert!(
            s.count(&format!(
                "SELECT COUNT(*) FROM notifications n JOIN events ev ON ev.id = n.event_id
                  WHERE ev.type = 'DEADLOCK_WARNING' AND n.recipient = (SELECT id FROM agents WHERE name = '{who}')"
            )) >= 1,
            "{who} 应收到互锁告警通知"
        );
    }

    // 第三次 tick：仍展示告警，不重复写事件
    let t = s.text("老金", &["tick"]);
    assert!(t.contains("互锁告警 1 对"), "告警未解前每轮都应展示: {t}");
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 1);

    let board = s.text("老金", &["board"]);
    assert!(board.contains("⚠ 互锁") && board.contains("找主理人裁决"), "board 应展示互锁: {board}");
}

#[test]
fn mutual_message_waits_escalate_and_threshold_is_configurable() {
    let s = Sandbox::new("mutual");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.join("小美", "frontend");
    s.ok("老金", &["steward", "take"]);

    s.ok("阿毛", &["msg", "send", "--to", "小美", "--type", "question", "--subject", "接口定了吗", "--body", "在等你"]);
    s.ok("小美", &["msg", "send", "--to", "阿毛", "--type", "question", "--subject", "字段定了吗", "--body", "在等你"]);

    // 阈值可配：把重复次数调成 1，第一次 tick 就告警
    s.set_config("warn_repeats = 2", "warn_repeats = 1");
    let t = s.text("老金", &["tick"]);
    assert!(t.contains("互锁告警 1 对"), "配置 warn_repeats=1 后首次 tick 应告警: {t}");
    assert!(t.contains("消息互等"), "应说明是消息互等: {t}");
    assert!(t.contains("阿毛") && t.contains("小美") && t.contains("↔"), "应指出这对 Agent: {t}");
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 1);
    for who in ["阿毛", "小美"] {
        assert!(
            s.count(&format!(
                "SELECT COUNT(*) FROM notifications n JOIN events ev ON ev.id = n.event_id
                  WHERE ev.type = 'DEADLOCK_WARNING' AND n.recipient = (SELECT id FROM agents WHERE name = '{who}')"
            )) >= 1,
            "{who} 应收到互锁告警通知"
        );
    }

    // 再 tick 不重复发
    s.ok("老金", &["tick"]);
    assert_eq!(s.count("SELECT COUNT(*) FROM events WHERE type = 'DEADLOCK_WARNING'"), 1);
}
