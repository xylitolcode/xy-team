//! 项目主理人：身份唯一性、编排权限、当前目标。
//!
//! 这一层的关键不是"功能能用"，而是**不能让 Agent 自封**：
//! 一旦谁都能把自己写成主理人，编排权就没有意义，死锁治理也就无从谈起。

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
    format!("team-steward-{tag}-{nanos}")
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

    fn err(&self, agent: &str, args: &[&str]) -> String {
        let mut full = vec!["--agent", agent, "--format", "json"];
        full.extend_from_slice(args);
        let out = self.raw(&full);
        assert!(!out.status.success(), "命令 {args:?} 本该失败却成功了: {}", stdout(&out));
        let v: Value = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
        v["error"]["code"].as_str().unwrap_or("<none>").to_string()
    }

    fn join(&self, name: &str, role: &str) {
        assert!(
            self.raw(&["join", "--name", name, "--role", role]).status.success(),
            "join {name} 失败"
        );
    }

    /// 直接把库当数据看：租约到期要 20 分钟，测试等不起，只能改时间
    fn sql(&self, statement: &str) {
        let path = self.root.join(".agent-team").join("state").join("team.db");
        let conn = rusqlite::Connection::open(path).expect("打不开库");
        conn.execute_batch(statement).expect("SQL 执行失败");
    }

    fn task(&self, agent: &str, title: &str, extra: &[&str]) -> String {
        let mut args = vec!["task", "create", title];
        args.extend_from_slice(extra);
        self.ok(agent, &args)["data"]["task"]["code"].as_str().unwrap().to_string()
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn first_steward_must_be_human() {
    let s = Sandbox::new("first");
    s.join("老金", "human");
    s.join("阿毛", "backend");

    // 还没任命时，普通 Agent 不能自封 —— 否则编排权等于没人管
    assert_eq!(s.err("阿毛", &["steward", "take"]), "PERMISSION_DENIED");

    let v = s.ok("老金", &["steward", "take"]);
    assert_eq!(v["data"]["steward"]["name"], "老金");

    // 已经有人当了，另一个 Agent 也顶不掉
    assert_eq!(s.err("阿毛", &["steward", "take"]), "PERMISSION_DENIED");

    let show = s.ok("阿毛", &["steward"]);
    assert_eq!(show["data"]["steward"]["name"], "老金");
}

#[test]
fn steward_transfer_needs_current_steward_or_human() {
    let s = Sandbox::new("transfer");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.join("小美", "reviewer");
    s.ok("老金", &["steward", "take"]);

    // 不相关的人不能改主理人
    assert_eq!(
        s.err("小美", &["steward", "transfer", "--to", "阿毛", "--reason", "我想换"]),
        "PERMISSION_DENIED"
    );

    // 换人必须给原因：这条会进事件流，事后复盘靠它
    assert_eq!(
        s.err("老金", &["steward", "transfer", "--to", "阿毛"]),
        "USAGE_ERROR"
    );

    let v = s.ok("老金", &["steward", "transfer", "--to", "阿毛", "--reason", "分工调整"]);
    assert_eq!(v["data"]["steward"]["name"], "阿毛");

    // 换完之后，新的主理人就能定目标了
    s.ok("阿毛", &["focus", "set", "登录页改版", "--accept", "灰度 10% 无报错"]);
    // human 是用户的代理，始终保留否决权：换人不等于交权
    s.ok("老金", &["focus", "set", "用户改主意了"]);
    // 但普通 Agent 仍然不行
    assert_eq!(s.err("小美", &["focus", "set", "我也想定"]), "PERMISSION_DENIED");
}

#[test]
fn focus_is_a_steward_permission() {
    let s = Sandbox::new("focus");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.ok("老金", &["steward", "take"]);

    // 定目标是编排权的一部分，普通 Agent 不能改
    assert_eq!(s.err("阿毛", &["focus", "set", "偷偷换方向"]), "PERMISSION_DENIED");

    let v = s.ok("老金", &["focus", "set", "支付对账上线", "--accept", "对账差异为 0"]);
    assert_eq!(v["data"]["focus"]["text"], "支付对账上线");
    assert_eq!(v["data"]["focus"]["acceptance"], "对账差异为 0");

    // 主理人自己也能改，不必再看 human
    let v = s.ok("老金", &["focus", "set", "换一个目标"]);
    assert_eq!(v["data"]["focus"]["text"], "换一个目标");
    assert_eq!(v["data"]["focus"]["acceptance"], Value::Null);

    let v = s.ok("阿毛", &["focus"]);
    assert_eq!(v["data"]["focus"]["text"], "换一个目标");

    let v = s.ok("老金", &["focus", "clear"]);
    assert_eq!(v["data"]["cleared"], true);
    let v = s.ok("阿毛", &["focus"]);
    assert_eq!(v["data"]["focus"], Value::Null);
}

#[test]
fn focus_change_is_announced_to_everyone() {
    let s = Sandbox::new("announce");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.ok("老金", &["steward", "take"]);
    s.ok("老金", &["focus", "set", "登录页改版"]);

    // 事件流里留痕，谁改的、原来是什么，一眼可见
    let v = s.ok("老金", &["event", "list", "--type", "FOCUS_SET"]);
    let events = v["data"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "一次设定应该只留一条事件");

    // 别人随便跑一条命令都能看到这条通知（命令尾巴），不必专门去翻收件箱
    let out = s.raw(&["--agent", "阿毛", "focus", "show"]);
    let text = stdout(&out);
    assert!(text.contains("登录页改版"), "阿毛应该看到当前目标: {text}");
    assert!(text.contains("定目标"), "阿毛应该在尾巴里收到目标变更通知: {text}");
}

#[test]
fn focus_rejects_empty_and_overlong() {
    let s = Sandbox::new("limits");
    s.join("老金", "human");
    s.ok("老金", &["steward", "take"]);

    assert_eq!(s.err("老金", &["focus", "set", ""]), "USAGE_ERROR");
    assert_eq!(s.err("老金", &["focus", "set", "   "]), "USAGE_ERROR");

    let long = "长".repeat(81);
    assert_eq!(s.err("老金", &["focus", "set", &long]), "USAGE_ERROR");

    // 验收标准同样有上限，免得把整份验收文档塞进目标字段
    let long_accept = "验".repeat(161);
    assert_eq!(
        s.err("老金", &["focus", "set", "目标", "--accept", &long_accept]),
        "USAGE_ERROR"
    );
}

#[test]
fn claim_starts_a_lease_and_beat_extends_it() {
    let s = Sandbox::new("lease");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    let code = s.task("老金", "接口联调", &[]);

    s.ok("阿毛", &["task", "claim", &code]);
    let v = s.ok("阿毛", &["task", "show", &code]);
    let lease = v["data"]["task"]["lease_expires_at"].as_i64().expect("领了卡就该有租约");
    assert!(lease > 0);

    // 长任务不碰账本时，手动心跳把租约顶住
    s.sql("UPDATE tasks SET lease_expires_at = 1");
    let v = s.ok("阿毛", &["task", "beat", &code]);
    let extended = v["data"]["task"]["lease_expires_at"].as_i64().unwrap();
    assert!(extended > 1, "beat 应该把租约往后推");

    // 别人续不了：否则谁都能给别人的卡续命
    assert_eq!(s.err("老金", &["task", "beat", &code]), "PERMISSION_DENIED");
}

#[test]
fn completing_clears_the_lease() {
    let s = Sandbox::new("lease-clear");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    let code = s.task("老金", "小改动", &["--review", "auto"]);

    s.ok("阿毛", &["task", "claim", &code]);
    s.ok("阿毛", &["task", "start", &code]);
    s.ok("阿毛", &["task", "submit", &code]);

    let v = s.ok("阿毛", &["task", "show", &code]);
    assert_eq!(v["data"]["task"]["status"], "completed");
    assert_eq!(
        v["data"]["task"]["lease_expires_at"],
        Value::Null,
        "收尾的卡还挂着租约，下一轮扫描会留下莫名其妙的回收记录"
    );
}

#[test]
fn tick_reclaims_expired_lease_and_dry_run_does_not_touch_data() {
    let s = Sandbox::new("tick-lease");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.ok("老金", &["steward", "take"]);
    let code = s.task("老金", "一版迁移脚本", &[]);
    s.ok("阿毛", &["task", "claim", &code]);

    // 模拟阿毛失联：租约到期
    s.sql("UPDATE tasks SET lease_expires_at = 0");

    // 演练：报告里看得见，库里什么也没动
    let v = s.ok("老金", &["tick", "--dry-run"]);
    assert_eq!(v["data"]["reclaimed"].as_array().unwrap().len(), 1);
    let after = s.ok("阿毛", &["task", "show", &code]);
    assert_eq!(after["data"]["task"]["status"], "claimed", "演练不该落库");

    // 真跑：卡回到待认领，事件留痕
    let v = s.ok("老金", &["tick"]);
    assert_eq!(v["data"]["reclaimed"][0]["code"], code);
    let after = s.ok("阿毛", &["task", "show", &code]);
    assert_eq!(after["data"]["task"]["status"], "available");
    assert_eq!(after["data"]["task"]["assignee"], Value::Null);

    let v = s.ok("老金", &["event", "list", "--type", "TASK_LEASE_EXPIRED"]);
    assert_eq!(v["data"]["events"].as_array().unwrap().len(), 1);
}

#[test]
fn tick_unblocks_a_task_once_its_dependency_is_done() {
    let s = Sandbox::new("tick-unblock");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.ok("老金", &["steward", "take"]);

    let upstream = s.task("老金", "先定接口字段", &["--review", "auto"]);
    let downstream = s.task("老金", "再联调", &[]);
    s.ok("老金", &["task", "depend", &downstream, &upstream]);

    s.ok("阿毛", &["task", "claim", &downstream]);
    s.ok("阿毛", &["task", "start", &downstream]);
    s.ok("阿毛", &["task", "block", &downstream, "--reason", "等上游字段"]);

    // 上游还没做完：不该动
    let v = s.ok("老金", &["tick"]);
    assert_eq!(v["data"]["unblocked"].as_array().unwrap().len(), 0);

    // 上游做完：机械解开，负责人还是阿毛
    s.ok("老金", &["task", "claim", &upstream]);
    s.ok("老金", &["task", "start", &upstream]);
    s.ok("老金", &["task", "submit", &upstream]);

    let v = s.ok("老金", &["tick"]);
    assert_eq!(v["data"]["unblocked"].as_array().unwrap().len(), 1);
    assert_eq!(v["data"]["unblocked"][0]["to_status"], "claimed");

    let after = s.ok("阿毛", &["task", "show", &downstream]);
    assert_eq!(after["data"]["task"]["status"], "claimed");
    assert_eq!(after["data"]["task"]["block_reason"], Value::Null);
}

#[test]
fn append_keeps_one_card_and_revives_it() {
    let s = Sandbox::new("append");
    s.join("老金", "human");
    s.join("阿毛", "backend");

    let code = s.task("老金", "导出报表", &["--review", "auto"]);
    s.ok("阿毛", &["task", "claim", &code]);
    s.ok("阿毛", &["task", "start", &code]);
    s.ok("阿毛", &["task", "submit", &code]);

    // 用户改主意：还是这张卡，别另开
    let v = s.ok("老金", &["task", "append", &code, "--what", "日期统一成 UTC"]);
    assert_eq!(v["data"]["task"]["round"], 2);
    assert_eq!(v["data"]["task"]["status"], "available");
    assert_eq!(v["data"]["task"]["assignee"], Value::Null);

    // 第二轮的活照样走完
    s.ok("阿毛", &["task", "claim", &code]);
    s.ok("阿毛", &["task", "start", &code]);
    s.ok("阿毛", &["task", "submit", &code]);

    let v = s.ok("老金", &["task", "rounds", &code]);
    let rounds = v["data"]["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 2);
    assert_eq!(rounds[0]["status"], "closed");
    assert_eq!(rounds[1]["what"], "日期统一成 UTC");
    assert_eq!(rounds[1]["status"], "closed", "做完的轮次该关上");

    // 不相干的人不能给别人的卡加轮：他自己不是负责人，也不是编排者。
    // 想提改动就留一条备注，等主理人定性。
    s.join("大壮", "backend");
    assert_eq!(
        s.err("大壮", &["task", "append", &code, "--what", "顺手加个 CSV"]),
        "PERMISSION_DENIED"
    );
}

#[test]
fn note_is_recorded_then_triaged_by_steward_only() {
    let s = Sandbox::new("note");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.join("小美", "reviewer");
    let code = s.task("老金", "改渲染层", &[]);

    let v = s.ok("阿毛", &["task", "note", &code, "--body", "用户说顺便把图标也换掉"]);
    let short = v["data"]["note"]["short"].as_str().unwrap().to_string();
    assert_eq!(v["data"]["note"]["status"], "pending");

    let v = s.ok("老金", &["note", "list"]);
    assert_eq!(v["data"]["notes"].as_array().unwrap().len(), 1);

    // 备注只是"一句话"，改不改由主理人判
    assert_eq!(s.err("阿毛", &["note", "triage", &short, "append"]), "PERMISSION_DENIED");
    s.ok("老金", &["steward", "take"]);
    assert_eq!(s.err("小美", &["note", "triage", &short, "append"]), "PERMISSION_DENIED");

    let v = s.ok("老金", &["note", "triage", &short, "append", "--as", "并到这张卡"]);
    assert_eq!(v["data"]["note"]["status"], "triaged");
    assert_eq!(v["data"]["note"]["verdict"], "append");

    let v = s.ok("老金", &["note", "list"]);
    assert_eq!(v["data"]["notes"].as_array().unwrap().len(), 0);

    // 定性过一次就不再判
    assert_eq!(
        s.err("老金", &["note", "triage", &short, "ignore"]),
        "MESSAGE_STATE_INVALID"
    );
}

#[test]
fn wip_limit_stops_the_fourth_claim() {
    let s = Sandbox::new("wip");
    s.join("老金", "human");
    s.join("阿毛", "backend");

    let codes: Vec<String> = ["一", "二", "三", "四"]
        .iter()
        .map(|t| s.task("老金", t, &[]))
        .collect();

    for code in &codes[..3] {
        s.ok("阿毛", &["task", "claim", code]);
    }
    // 第四张：手上已经三张，先交一张再领
    assert_eq!(s.err("阿毛", &["task", "claim", &codes[3]]), "TASK_LIMIT_REACHED");

    // 阻塞的不占额度：他在等别人，不是不干活
    s.ok("阿毛", &["task", "start", &codes[0]]);
    s.ok("阿毛", &["task", "block", &codes[0], "--reason", "等上游确认"]);
    s.ok("阿毛", &["task", "claim", &codes[3]]);

    // 释放也算腾出额度
    s.ok("阿毛", &["task", "release", &codes[3]]);
    s.ok("阿毛", &["task", "claim", &codes[3]]);
}

#[test]
fn steward_can_orchestrate_but_not_approve() {
    let s = Sandbox::new("orchestrate");
    s.join("老金", "human");
    s.join("阿毛", "backend");
    s.join("小美", "reviewer");
    s.join("大壮", "backend");

    // 主理人交给一个非 human 角色的人：权限来自职位，不来自角色名
    s.ok("老金", &["steward", "take"]);
    s.ok(
        "老金",
        &["steward", "transfer", "--to", "阿毛", "--reason", "老金去休假"],
    );

    let code = s.task("小美", "改渲染层", &[]);
    s.ok("小美", &["task", "claim", &code]);
    s.ok("小美", &["task", "start", &code]);

    // 干活的人不能动别人的卡
    assert_eq!(s.err("大壮", &["task", "cancel", &code]), "PERMISSION_DENIED");
    assert_eq!(
        s.err("大壮", &["task", "transfer", &code, "--to", "大壮", "--reason", "我要干"]),
        "PERMISSION_DENIED"
    );

    // 主理人可以改派：别的卡挂住了，换个人接手是断环的第一步
    let other = s.task("小美", "补文档", &[]);
    s.ok("阿毛", &["task", "assign", &other, "--to", "大壮"]);

    // 但他不能替人点「干完了」：那张卡还得小美交、reviewer 收
    s.ok("小美", &["task", "submit", &code]);
    assert_eq!(s.err("阿毛", &["task", "complete", &code]), "PERMISSION_DENIED");
    s.ok("阿毛", &["task", "cancel", &code]);
}

#[test]
fn tick_requires_the_steward() {
    let s = Sandbox::new("tick-perm");
    s.join("老金", "human");
    s.join("阿毛", "backend");

    // 普通 Agent 跑不了调度，哪怕还没任命主理人
    assert_eq!(s.err("阿毛", &["tick"]), "PERMISSION_DENIED");
    // human 是用户的代理：不接任主理人也能直接跑（与 docs 口径一致）
    s.ok("老金", &["tick"]);
    s.ok("老金", &["steward", "take"]);
    assert_eq!(s.err("阿毛", &["tick"]), "PERMISSION_DENIED");
    s.ok("老金", &["tick"]);
}

#[test]
fn board_shows_focus_counts_and_traps_without_an_identity() {
    let s = Sandbox::new("board");
    s.join("老金", "human");
    s.join("阿毛", "backend");

    s.ok("老金", &["steward", "take"]);
    s.ok("老金", &["focus", "set", "对账上线", "--accept", "差异为 0"]);

    let done = s.task("老金", "已完成的一张", &[]);
    s.ok("阿毛", &["task", "claim", &done]);
    s.ok("阿毛", &["task", "start", &done]);
    s.ok("阿毛", &["task", "submit", &done]);
    s.ok("老金", &["task", "complete", &done]);

    let ready = s.task("老金", "没人领的", &[]);
    let blocked = s.task("老金", "等上面的", &[]);
    s.ok("老金", &["task", "depend", &blocked, &done]);
    s.ok("阿毛", &["task", "claim", &blocked]);
    s.ok("阿毛", &["task", "start", &blocked]);
    s.ok("阿毛", &["task", "block", &blocked, "--reason", "等确认"]);
    s.ok("阿毛", &["task", "note", &ready, "--body", "用户说顺便换图标"]);

    // 过期的租约：现在手上那张没救了，看板要把它摆出来
    s.sql("UPDATE tasks SET lease_expires_at = 0 WHERE status = 'blocked'");

    // board 不需要身份：新人上来第一件事就是看这一屏
    let out = s.raw(&["--format", "json", "board"]);
    assert!(out.status.success(), "board 失败: {}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let data = &v["data"];

    assert_eq!(data["focus"]["text"], "对账上线");
    assert_eq!(data["steward"]["name"], "老金");
    assert_eq!(data["counts"]["blocked"], 1);
    assert!(data["counts"]["ready"].as_i64().unwrap() >= 1);
    assert_eq!(data["notes_pending"].as_array().unwrap().len(), 1);
}
