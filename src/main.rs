mod agents;
mod auth;
mod cli;
mod config;
mod db;
mod deadlock;
mod decisions;
mod deps;
mod docs;
mod error;
mod events;
mod identity;
mod idem;
mod messages;
mod milestones;
mod mode;
mod notices;
mod notes;
mod pits;
mod project;
mod snapshot;
mod steward;
mod tasks;
mod tui;
mod update;
mod util;
mod views;
mod wait;

use clap::Parser;
use cli::{
    Cli, Command, DecisionCmd, EventCmd, FocusCmd, Format, MilestoneCmd, ModeCmd, MsgCmd, NoteCmd,
    PitCmd, StewardCmd, TaskCmd, UpdateCmd,
};
use config::PROTOCOL_VERSION;
use error::{AppError, ErrorCode, Result};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::path::PathBuf;
use tasks::{Op, Task, APPEND_WARN_HINT};
use util::now_ts;

struct Report {
    text: String,
    data: Value,
}

struct ProjectCtx {
    root: PathBuf,
    project_id: String,
    project_name: String,
    config: config::ProjectConfig,
}

// ---------------------------------------------------------------- 身份矩阵

/// 命令对身份的三种要求。这张表是"哪些命令必须传身份"的唯一答案，
/// 同时也是 `team access` 的输出源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdentityNeed {
    /// 写账本，必须知道自己是谁
    Required,
    /// 有身份更好（能带上"我的"视角），没有也放行
    Optional,
    /// 跟身份无关：建立身份、纯读、本地文件操作
    NotNeeded,
}

impl IdentityNeed {
    fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
            Self::NotNeeded => "not-needed",
        }
    }
}

/// 命令名 → 身份要求 → 一句说明。名字是 `team <命令>` 的写法
const ACCESS_ROWS: &[(&str, IdentityNeed, &str)] = &[
    ("init", IdentityNeed::NotNeeded, "建项目目录，还没有任何身份"),
    ("join", IdentityNeed::NotNeeded, "生成身份本身，不能要求先有身份"),
    ("whoami", IdentityNeed::Required, "就是问我是谁，得能解析出来"),
    ("agents", IdentityNeed::NotNeeded, "看队友名单，公开"),
    ("schema", IdentityNeed::NotNeeded, "看表结构，公开"),
    ("access", IdentityNeed::NotNeeded, "就是这张表"),
    ("render", IdentityNeed::NotNeeded, "重算人读文档，纯文件操作"),
    ("export", IdentityNeed::NotNeeded, "导快照，只读"),
    ("import", IdentityNeed::NotNeeded, "整体导入，人来兜底的操作"),
    ("gc", IdentityNeed::NotNeeded, "清过期幂等键，不需要落在谁头上"),
    ("update", IdentityNeed::NotNeeded, "换二进制，跟项目无关"),
    ("claim", IdentityNeed::Required, "认领角色，要记在谁头上"),
    ("inbox", IdentityNeed::Required, "收件箱是「我的」"),
    ("next", IdentityNeed::Required, "建议按我的任务算"),
    ("mode", IdentityNeed::Optional, "看模式公开；带身份会按「我」排除自己的卡"),
    ("mode.set", IdentityNeed::Required, "改默认值要记在谁头上"),
    ("off", IdentityNeed::Required, "下班是「我」的声明，得署名"),
    ("on", IdentityNeed::Required, "上班同上"),
    ("context", IdentityNeed::Required, "上下文按我的视角拼"),
    ("wait", IdentityNeed::Required, "要写自己的事件游标"),
    ("batch", IdentityNeed::NotNeeded, "批量执行壳子，身份由里面每条命令各自决定"),
    ("tui", IdentityNeed::NotNeeded, "只读看板，给人看；绝不带身份——带了就会写 last_seen"),
    ("event.list", IdentityNeed::Optional, "有身份顺带给游标，没有也能读"),
    ("msg.send", IdentityNeed::Required, "发件人必须有身份"),
    ("msg.list", IdentityNeed::Required, "看「发给我的」"),
    ("msg.show", IdentityNeed::Required, "读一条消息得能证明你在会话里"),
    ("msg.reply", IdentityNeed::Required, "回复得署名"),
    ("msg.ack", IdentityNeed::Required, "确认得署名"),
    ("msg.resolve", IdentityNeed::Required, "标记解决得署名"),
    ("task.create", IdentityNeed::Required, "建卡要留创建者"),
    ("task.list", IdentityNeed::Optional, "看板公开；--mine / --participating 才要身份"),
    ("task.show", IdentityNeed::Optional, "看单卡公开"),
    ("task.tree", IdentityNeed::Optional, "看子树公开"),
    ("task.deps", IdentityNeed::Optional, "看依赖公开"),
    ("task.available", IdentityNeed::Required, "按我的角色筛"),
    ("task.claim", IdentityNeed::Required, "认领写账本"),
    ("task.assign", IdentityNeed::Required, "指派写账本"),
    ("task.join", IdentityNeed::Required, "加入协作写账本"),
    ("task.leave", IdentityNeed::Required, "退出协作写账本"),
    ("task.start", IdentityNeed::Required, "推进状态写账本"),
    ("task.block", IdentityNeed::Required, "推进状态写账本"),
    ("task.submit", IdentityNeed::Required, "推进状态写账本"),
    ("task.review", IdentityNeed::Required, "推进状态写账本"),
    ("task.reject", IdentityNeed::Required, "推进状态写账本"),
    ("task.complete", IdentityNeed::Required, "推进状态写账本"),
    ("task.cancel", IdentityNeed::Required, "推进状态写账本"),
    ("task.release", IdentityNeed::Required, "推进状态写账本"),
    ("task.transfer", IdentityNeed::Required, "换负责人要留痕"),
    ("task.delete", IdentityNeed::Required, "删卡要留墓碑"),
    ("task.depend", IdentityNeed::Required, "写依赖边"),
    ("task.undepend", IdentityNeed::Required, "删依赖边"),
    ("task.beat", IdentityNeed::Required, "续租得证明卡在你手里"),
    ("task.append", IdentityNeed::Required, "续轮要留是谁追加的"),
    ("task.rounds", IdentityNeed::Optional, "轮次历史公开"),
    ("task.update", IdentityNeed::Required, "改内容要留是谁改的、为什么改"),
    ("task.history", IdentityNeed::Optional, "版本历史公开"),
    ("task.note", IdentityNeed::Required, "备注要记在提的人头上"),
    ("task.say", IdentityNeed::Required, "在任务里发言得署名"),
    ("note.list", IdentityNeed::Optional, "待定性清单公开，谁都能看"),
    ("note.triage", IdentityNeed::Required, "定性是编排动作"),
    ("milestone.create", IdentityNeed::Required, "开里程碑要留创建者"),
    ("milestone.list", IdentityNeed::Optional, "里程碑公开"),
    ("milestone.show", IdentityNeed::Optional, "里程碑公开"),
    ("milestone.lock", IdentityNeed::Required, "锁定是权限动作"),
    ("milestone.unlock", IdentityNeed::Required, "解锁是权限动作"),
    ("pit.add", IdentityNeed::Required, "坑要记在踩的人头上"),
    ("pit.list", IdentityNeed::Optional, "坑全员可见，新来的也能看"),
    ("pit.show", IdentityNeed::Optional, "坑全员可见"),
    ("pit.resolve", IdentityNeed::Required, "填坑要署名"),
    ("pit.reopen", IdentityNeed::Required, "重开要署名"),
    ("decision.propose", IdentityNeed::Required, "提案要署名"),
    ("decision.accept", IdentityNeed::Required, "定案要署名"),
    ("decision.reject", IdentityNeed::Required, "否决要署名"),
    ("decision.list", IdentityNeed::Optional, "决策公开"),
    ("decision.export", IdentityNeed::Optional, "决策公开"),
    ("focus", IdentityNeed::Optional, "当前目标公开，谁都能看"),
    ("focus.set", IdentityNeed::Required, "定目标要署名"),
    ("focus.clear", IdentityNeed::Required, "清目标要署名"),
    ("steward", IdentityNeed::Optional, "主理人与目标公开"),
    ("steward.take", IdentityNeed::Required, "接任主理人要记在谁头上"),
    ("steward.transfer", IdentityNeed::Required, "换主理人是权限动作"),
    ("tick", IdentityNeed::Required, "一轮调度，要主理人身份"),
    ("board", IdentityNeed::Optional, "一屏简报公开，谁来都能先看这一屏"),
];

/// 命令名，用来查表。粒度到子命令，因为 `task list` 不要身份、`task claim` 要
fn identity_name(cmd: &Command) -> String {
    match cmd {
        Command::Init { .. } => "init".into(),
        Command::Join { .. } => "join".into(),
        Command::Claim { .. } => "claim".into(),
        Command::Whoami => "whoami".into(),
        Command::Agents => "agents".into(),
        Command::Schema => "schema".into(),
        Command::Access => "access".into(),
        Command::Render { .. } => "render".into(),
        Command::Export { .. } => "export".into(),
        Command::Import { .. } => "import".into(),
        Command::Gc { .. } => "gc".into(),
        Command::Update { .. } => "update".into(),
        Command::Inbox => "inbox".into(),
        Command::Next => "next".into(),
        Command::Mode { action } => match action {
            Some(ModeCmd::Set { .. }) => "mode.set",
            _ => "mode",
        }
        .into(),
        Command::Focus { action } => match action {
            Some(FocusCmd::Set { .. }) => "focus.set",
            Some(FocusCmd::Clear) => "focus.clear",
            _ => "focus",
        }
        .into(),
        Command::Steward { action } => match action {
            Some(StewardCmd::Take { .. }) => "steward.take",
            Some(StewardCmd::Transfer { .. }) => "steward.transfer",
            _ => "steward",
        }
        .into(),
        Command::Tick { .. } => "tick".into(),
        Command::Board => "board".into(),
        Command::Off { .. } => "off".into(),
        Command::On => "on".into(),
        Command::Context { .. } => "context".into(),
        Command::Wait { .. } => "wait".into(),
        Command::Batch { .. } => "batch".into(),
        Command::Tui => "tui".into(),
        Command::Event { .. } => "event.list".into(),
        Command::Msg { cmd } => match cmd {
            MsgCmd::Send { .. } => "msg.send",
            MsgCmd::List { .. } => "msg.list",
            MsgCmd::Show { .. } => "msg.show",
            MsgCmd::Reply { .. } => "msg.reply",
            MsgCmd::Decline { .. } => "msg.decline",
            MsgCmd::Close { .. } => "msg.close",
            MsgCmd::Ack { .. } => "msg.ack",
            MsgCmd::Resolve { .. } => "msg.resolve",
        }
        .into(),
        Command::Task { cmd } => match cmd {
            TaskCmd::Create { .. } => "task.create",
            TaskCmd::List { .. } => "task.list",
            TaskCmd::Show { .. } => "task.show",
            TaskCmd::Tree { .. } => "task.tree",
            TaskCmd::Deps { .. } => "task.deps",
            TaskCmd::Available { .. } => "task.available",
            TaskCmd::Claim { .. } => "task.claim",
            TaskCmd::Assign { .. } => "task.assign",
            TaskCmd::Join { .. } => "task.join",
            TaskCmd::Leave { .. } => "task.leave",
            TaskCmd::Start { .. } => "task.start",
            TaskCmd::Block { .. } => "task.block",
            TaskCmd::Submit { .. } => "task.submit",
            TaskCmd::Review { .. } => "task.review",
            TaskCmd::Reject { .. } => "task.reject",
            TaskCmd::Complete { .. } => "task.complete",
            TaskCmd::Cancel { .. } => "task.cancel",
            TaskCmd::Release { .. } => "task.release",
            TaskCmd::Transfer { .. } => "task.transfer",
            TaskCmd::Delete { .. } => "task.delete",
            TaskCmd::Depend { .. } => "task.depend",
            TaskCmd::Undepend { .. } => "task.undepend",
            TaskCmd::Beat { .. } => "task.beat",
            TaskCmd::Append { .. } => "task.append",
            TaskCmd::Rounds { .. } => "task.rounds",
            TaskCmd::Update { .. } => "task.update",
            TaskCmd::History { .. } => "task.history",
            TaskCmd::Note { .. } => "task.note",
            TaskCmd::Say { .. } => "task.say",
        }
        .into(),
        Command::Note { cmd } => match cmd {
            NoteCmd::Add { .. } => "task.note".into(),
            NoteCmd::List { .. } => "note.list".into(),
            NoteCmd::Triage { .. } => "note.triage".into(),
        },
        Command::Milestone { cmd } => match cmd {
            MilestoneCmd::Create { .. } => "milestone.create",
            MilestoneCmd::List { .. } => "milestone.list",
            MilestoneCmd::Show { .. } => "milestone.show",
            MilestoneCmd::Lock { .. } => "milestone.lock",
            MilestoneCmd::Unlock { .. } => "milestone.unlock",
        }
        .into(),
        Command::Pit { cmd } => match cmd {
            PitCmd::Add { .. } => "pit.add",
            PitCmd::List { .. } => "pit.list",
            PitCmd::Show { .. } => "pit.show",
            PitCmd::Resolve { .. } => "pit.resolve",
            PitCmd::Reopen { .. } => "pit.reopen",
        }
        .into(),
        Command::Decision { cmd } => match cmd {
            DecisionCmd::Propose { .. } => "decision.propose",
            DecisionCmd::Accept { .. } => "decision.accept",
            DecisionCmd::Reject { .. } => "decision.reject",
            DecisionCmd::List { .. } => "decision.list",
            DecisionCmd::Export { .. } => "decision.export",
        }
        .into(),
    }
}

/// 查表。查不到就当 Required——宁可多要一个身份，也不把写命令记到别人头上
fn identity_need(cmd: &Command) -> IdentityNeed {
    let name = identity_name(cmd);
    ACCESS_ROWS
        .iter()
        .find(|(row, _, _)| *row == name)
        .map(|(_, need, _)| *need)
        .unwrap_or(IdentityNeed::Required)
}

fn main() {
    // 为什么把 main 的活丢到线程里：Windows 给主线程的默认栈只有 1MB，
    // 而 debug 构建里「解析参数 + 几十条命令的大 match」栈帧比 release 大一个量级，
    // 加几组命令就会在启动时直接栈溢出——表现为连 `team --help` 都打不出来。
    // 放到自己指定的栈上跑，调试版和发布版行为一致，也跟平台默认值脱钩。
    const STACK: usize = 32 * 1024 * 1024;
    let code = std::thread::Builder::new()
        .name("team".to_string())
        .stack_size(STACK)
        .spawn(real_main)
        .expect("起不来工作线程")
        .join()
        .unwrap_or(1);
    std::process::exit(code);
}

fn real_main() -> i32 {
    let cli = Cli::parse();

    match run(&cli) {
        Ok(report) => {
            match cli.format {
                Format::Json => {
                    let payload = json!({
                        "ok": true,
                        "protocol_version": PROTOCOL_VERSION,
                        "data": report.data,
                    });
                    println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
                }
                Format::Text => println!("{}", report.text),
            }
            // batch 里有一段崩了，整串就不算成功：脚本按退出码判断时别被骗
            let failed = report.data.get("failed").and_then(Value::as_u64).unwrap_or(0);
            if matches!(cli.command, Command::Batch { .. }) && failed > 0 {
                return 1;
            }
            0
        }
        Err(err) => {
            match cli.format {
                // stdout 只输出结构化结果，错误一律走 stderr
                Format::Json => {
                    let payload = json!({
                        "ok": false,
                        "protocol_version": PROTOCOL_VERSION,
                        "error": {
                            "code": err.code.as_str(),
                            "message": err.message,
                            "details": err.details,
                            "cause": err.cause,
                        }
                    });
                    eprintln!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
                }
                Format::Text => {
                    eprintln!("错误: {}", err.message);
                    if let Some(cause) = &err.cause {
                        eprintln!("  原因: {cause}");
                    }
                }
            }
            err.code.exit_code()
        }
    }
}

fn run(cli: &Cli) -> Result<Report> {
    // batch 自己会逐段调度，不要让外层再套一层尾巴
    if let Command::Batch { script, keep_going } = &cli.command {
        return run_batch(cli, script, *keep_going);
    }
    let report = run_one(cli)?;
    // 成功的命令顺手把"我还没见过的通知"挂在末尾：Agent 不用专门去翻收件箱
    Ok(with_notice_tail(cli, report))
}

/// 跑一条命令：幂等层 / 派发 / 写命令后刷文档。不带命令尾巴。
fn run_one(cli: &Cli) -> Result<Report> {
    let outcome = if let (Some(label), Some(request_id)) = (write_label(&cli.command), cli.request_id.as_deref())
    {
        run_idempotent(cli, label, request_id)
    } else {
        dispatch(cli)
    };
    // 任何写命令跑完都刷新人读文档；失败不影响主命令结果
    if outcome.is_ok() && is_mutating(&cli.command) {
        if let Ok(root) = project::resolve_root(cli.project.as_deref()) {
            let _ = docs::render(&root);
        }
    }
    outcome
}

// ---------------------------------------------------------------- 批量执行

/// 跑 `team batch "a | b | c"`：每段是一条完整的 team 命令，结果一段一段隔开
fn run_batch(cli: &Cli, script: &str, keep_going: bool) -> Result<Report> {
    let segments = split_top_level(script, '|')
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if segments.is_empty() {
        return Err(AppError::new(ErrorCode::Usage, "batch 里没有命令。用法：team batch \"task start TASK-001 | task complete TASK-001\""));
    }

    let total = segments.len();
    let mut blocks: Vec<String> = Vec::new();
    let mut results: Vec<Value> = Vec::new();
    let mut failed = 0usize;
    let mut first_failure: Option<(usize, String, ErrorCode)> = None;

    for (index, segment) in segments.iter().enumerate() {
        let position = index + 1;
        let words = split_words(segment)?;
        if words.first().map(String::as_str) == Some("batch") {
            return Err(AppError::new(ErrorCode::Usage, "batch 不能再套 batch"));
        }
        let argv = build_segment_argv(cli, &words, position);

        let parsed = match Cli::try_parse_from(&argv) {
            Ok(parsed) => parsed,
            Err(err) => {
                // 解析失败也算这一段失败，同样受 --keep-going 控制
                let message = clap_brief(&err);
                failed += 1;
                blocks.push(format!(
                    "[{position}/{total}] {segment}\n✗ USAGE_ERROR · {message}"
                ));
                results.push(json!({
                    "index": position,
                    "command": segment,
                    "ok": false,
                    "error": { "code": "USAGE_ERROR", "message": message },
                }));
                if first_failure.is_none() {
                    first_failure = Some((position, message, ErrorCode::Usage));
                }
                if !keep_going {
                    blocks.push(format!(
                        "停在 [{}]，后面的 {} 条没跑。加 --keep-going 可以一路跑完。",
                        position,
                        total - position
                    ));
                    break;
                }
                continue;
            }
        };

        match run_one(&parsed) {
            Ok(report) => {
                blocks.push(format!("[{position}/{total}] {segment}\n{}", report.text));
                results.push(json!({
                    "index": position,
                    "command": segment,
                    "ok": true,
                    "data": report.data,
                }));
            }
            Err(err) => {
                failed += 1;
                let code = err.code;
                let message = err.message.clone();
                blocks.push(format!("[{position}/{total}] {segment}\n✗ {} · {}", code.as_str(), message));
                results.push(json!({
                    "index": position,
                    "command": segment,
                    "ok": false,
                    "error": { "code": code.as_str(), "message": message },
                }));
                if first_failure.is_none() {
                    first_failure = Some((position, err.message.clone(), code));
                }
                if !keep_going {
                    blocks.push(format!(
                        "停在 [{}]，后面的 {} 条没跑。加 --keep-going 可以一路跑完。",
                        position,
                        total - position
                    ));
                    break;
                }
            }
        }
    }

    let mut text = blocks.join("\n\n──────────\n");
    if failed > 0 {
        if let Some((position, _, code)) = &first_failure {
            text.push_str(&format!(
                "\n\n✗ {total} 条里有 {failed} 条失败（第一条是第 {position} 条，{}）",
                code.as_str()
            ));
        }
    }
    // 整串跑完只在最后挂一次尾巴，免得每条都念一遍
    let report = Report {
        text,
        data: json!({ "total": total, "failed": failed, "results": results }),
    };
    Ok(with_notice_tail(cli, report))
}

/// 把全局参数带到每一段里；段内自己写了的就不重复带
fn build_segment_argv(cli: &Cli, words: &[String], position: usize) -> Vec<String> {
    let mut argv: Vec<String> = vec!["team".to_string()];
    if !has_flag(words, "--format") && cli.format == Format::Json {
        argv.extend(["--format".into(), "json".into()]);
    }
    if !has_flag(words, "--agent") {
        if let Some(agent) = &cli.agent {
            argv.extend(["--agent".into(), agent.clone()]);
        }
    }
    if !has_flag(words, "--project") {
        if let Some(project) = &cli.project {
            argv.extend(["--project".into(), project.display().to_string()]);
        }
    }
    if !has_flag(words, "--request-id") {
        if let Some(request_id) = &cli.request_id {
            // 每段一份独立的幂等键，否则第二段会被当成第一段的重放
            argv.extend(["--request-id".into(), format!("{request_id}#{position}")]);
        }
    }
    argv.extend(words.iter().cloned());
    argv
}

fn has_flag(words: &[String], flag: &str) -> bool {
    words
        .iter()
        .any(|w| w == flag || w.starts_with(&format!("{flag}=")))
}

/// 按字符切分，引号里的分隔符不算
fn split_top_level(input: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
                current.push(ch);
            }
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                current.push(ch);
            }
            None if ch == separator => {
                parts.push(std::mem::take(&mut current));
            }
            None => current.push(ch),
        }
    }
    parts.push(current);
    parts
}

/// 迷你分词：认单双引号，引号外按空白切
fn split_words(segment: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    for ch in segment.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                has_token = true;
            }
            None if ch.is_whitespace() => {
                if has_token {
                    words.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            None => {
                current.push(ch);
                has_token = true;
            }
        }
    }
    if quote.is_some() {
        return Err(AppError::new(ErrorCode::Usage, format!("batch 里有没闭合的引号：{segment}")));
    }
    if has_token {
        words.push(current);
    }
    Ok(words)
}

/// clap 的报错动辄十几行，这里只留一句
fn clap_brief(err: &clap::Error) -> String {
    err.to_string()
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("参数有误")
        .to_string()
}

/// 这些命令自己就是通知，再挂尾巴等于重复念
fn skip_notice_tail(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Inbox
            | Command::Wait { .. }
            | Command::Event { .. }
            | Command::Init { .. }
            | Command::Join { .. }
            | Command::Render { .. }
            | Command::Export { .. }
            | Command::Import { .. }
            | Command::Update { .. }
            | Command::Access
            | Command::Schema
            | Command::Agents
            | Command::Gc { .. }
            // TUI 是纯观察者：尾巴会写游标、还会把通知置为已读，等于替 Agent 吃掉事件
            | Command::Tui
            | Command::Msg { cmd: MsgCmd::List { .. } }
            | Command::Msg { cmd: MsgCmd::Show { .. } }
    )
}

/// 欠条：谁还欠谁一个回复。命令尾巴和收件箱共用这一处口径。
///
/// Agent 不会记得「我发出去的问题还没人回」，上下文一压缩就忘。所以不靠自觉：
/// 它跑的任意一条命令都顺手把欠条顶到眼前，忘了也会被再念一遍。
fn debt_block(
    conn: &rusqlite::Connection,
    actor: &agents::Agent,
    owed_max: usize,
    wait_max: usize,
) -> String {
    let threads = match views::open_threads(conn, actor) {
        Ok(items) => items,
        Err(_) => return String::new(),
    };
    if threads.is_empty() {
        return String::new();
    }
    let now = util::now_ts();
    let owed: Vec<&views::OpenThread> = threads.iter().filter(|t| t.is_owed()).collect();
    // 刚发出去的问题不算「在等」：等满 2 分钟才值得提，否则每次发消息都被念一遍
    let waiting: Vec<&views::OpenThread> = threads
        .iter()
        .filter(|t| !t.is_owed())
        .filter(|t| now - t.oldest_at >= 120)
        .collect();

    let mut out = String::new();
    if !owed.is_empty() {
        out.push_str(&format!("\n📌 等你回（{}）", owed.len()));
        for thread in owed.iter().take(owed_max) {
            out.push_str(&format!(
                "\n  {} {}「{}」· {} · {} 条往来",
                thread.reply_to,
                thread.peer,
                thread.subject,
                util::ago(thread.oldest_at),
                thread.count
            ));
            if let Some(expects) = &thread.expects {
                out.push_str(&format!("\n     他要：{expects}"));
            }
        }
        if owed.len() > owed_max {
            out.push_str(&format!("\n  还有 {} 条，team inbox 看全", owed.len() - owed_max));
        }
    }
    if !waiting.is_empty() {
        out.push_str(&format!("\n⏳ 你在等（{}）", waiting.len()));
        for thread in waiting.iter().take(wait_max) {
            let stale = now - thread.oldest_at > 1800;
            out.push_str(&format!(
                "\n  {} {}「{}」· {}{}",
                thread.reply_to,
                thread.peer,
                thread.subject,
                util::ago(thread.oldest_at),
                if stale { " · 别干等，先干别的或自己拍板" } else { "" }
            ));
        }
        if waiting.len() > wait_max {
            out.push_str(&format!("\n  还有 {} 条", waiting.len() - wait_max));
        }
    }
    let mutual = views::mutual_waits(&threads);
    if !mutual.is_empty() {
        out.push_str(&format!(
            "\n⚠ 你和 {} 互相在等对方的回复，两边都不会动 —— 直接决策，或先回一条打破僵局",
            mutual.join("、")
        ));
    }
    out
}

/// 在报告末尾追加未读通知。失败不影响主命令——尾巴是附加价值，不是主线
fn with_notice_tail(cli: &Cli, report: Report) -> Report {
    if cli.format != Format::Text || skip_notice_tail(&cli.command) {
        return report;
    }
    let Ok(ctx) = project_ctx(cli) else {
        return report;
    };
    let Ok(mut conn) = open_db(&ctx) else {
        return report;
    };
    let Ok(Some(actor)) = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())
    else {
        return report;
    };

    let lines = notices::take(&mut conn, &actor.id, 5).unwrap_or_default();
    let backlog = if lines.is_empty() {
        0
    } else {
        notices::backlog(&conn, &actor.id).unwrap_or(0)
    };
    let debts = debt_block(&conn, &actor, 3, 2);
    if lines.is_empty() && debts.is_empty() {
        return report;
    }

    let mut text = report.text;
    if !lines.is_empty() {
        text.push_str("\n\n📬 新通知");
        for line in &lines {
            text.push_str(&format!("\n  {line}"));
        }
        if backlog > 0 {
            text.push_str(&format!("\n  还有 {backlog} 条，team inbox 看全"));
        }
    }
    if !debts.is_empty() {
        text.push_str("\n");
        text.push_str(&debts);
    }
    Report { text, data: report.data }
}

/// 会不会改业务数据。查询、导出、更新二进制都不算。
fn is_mutating(cmd: &Command) -> bool {
    match cmd {
        Command::Init { .. } | Command::Join { .. } | Command::Claim { .. } | Command::Import { .. } => true,
        Command::Task { cmd } => matches!(
            cmd,
            TaskCmd::Create { .. }
                | TaskCmd::Claim { .. }
                | TaskCmd::Assign { .. }
                | TaskCmd::Join { .. }
                | TaskCmd::Leave { .. }
                | TaskCmd::Start { .. }
                | TaskCmd::Block { .. }
                | TaskCmd::Submit { .. }
                | TaskCmd::Review { .. }
                | TaskCmd::Reject { .. }
                | TaskCmd::Complete { .. }
                | TaskCmd::Cancel { .. }
                | TaskCmd::Delete { .. }
                | TaskCmd::Release { .. }
                | TaskCmd::Depend { .. }
                | TaskCmd::Undepend { .. }
                | TaskCmd::Append { .. }
                | TaskCmd::Update { .. }
                | TaskCmd::Note { .. }
                | TaskCmd::Say { .. }
        ),

        Command::Msg { cmd } => !matches!(cmd, MsgCmd::List { .. } | MsgCmd::Show { .. }),
        Command::Milestone { cmd } => {
            !matches!(cmd, MilestoneCmd::List { .. } | MilestoneCmd::Show { .. })
        }
        Command::Pit { cmd } => !matches!(cmd, PitCmd::List { .. } | PitCmd::Show { .. }),
        Command::Note { cmd } => !matches!(cmd, NoteCmd::List { .. }),
        Command::Decision { cmd } => {
            !matches!(cmd, DecisionCmd::List { .. } | DecisionCmd::Export { .. })
        }
        Command::Mode { action } => matches!(action, Some(ModeCmd::Set { .. })),
        Command::Focus { action } => matches!(
            action,
            Some(FocusCmd::Set { .. }) | Some(FocusCmd::Clear)
        ),
        Command::Steward { action } => {
            matches!(action, Some(StewardCmd::Take { .. }) | Some(StewardCmd::Transfer { .. }))
        }
        // 一轮调度会回收租约、解阻塞，是写
        Command::Tick { .. } => true,
        // 上下班会改看板的队友表，算写命令
        Command::Off { .. } | Command::On => true,
        _ => false,
    }
}

/// 带 --request-id 的写命令走这里：同一 request-id 只真正执行一次
fn run_idempotent(cli: &Cli, label: &str, request_id: &str) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let db_path = project::db_path(&ctx.root);
    // 幂等键按身份隔离。但 join / init 这类命令天生是"还没有身份"时才跑的，
    // 在这里要身份就成了鸡生蛋：给它们一个匿名作用域，别拦
    let scope = {
        let conn = open_db(&ctx)?;
        match auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())? {
            Some(actor) => actor.id,
            None => match identity_need(&cli.command) {
                IdentityNeed::NotNeeded => "@anonymous".to_string(),
                _ => {
                    // 这里再跑一次完整校验，只为抛出带提示的标准错误
                    return Err(auth::authenticate(&conn, &ctx.project_id, cli.agent.as_deref())
                        .err()
                        .unwrap_or_else(|| AppError::new(ErrorCode::AuthFailed, "未解析到身份")));
                }
            },
        }
    };

    if let Some(cached) = idem::reserve(&db_path, &scope, request_id, label)? {
        let mut data = cached;
        if let Some(map) = data.as_object_mut() {
            map.insert("replayed".to_string(), json!(true));
            map.insert("request_id".to_string(), json!(request_id));
        }
        return Ok(Report {
            text: format!("幂等命中：{label} · request-id {request_id} 已执行过，返回首次结果"),
            data,
        });
    }

    let outcome = dispatch(cli);
    match &outcome {
        Ok(report) => idem::complete(&db_path, &scope, request_id, &report.data)?,
        // 失败不占用 request-id，允许原样重试
        Err(_) => idem::abandon(&db_path, &scope, request_id)?,
    }
    outcome
}

/// 只有写命令参与幂等；查询命令带 --request-id 也不会被拦
fn write_label(cmd: &Command) -> Option<&'static str> {
    match cmd {
        Command::Join { .. } => Some("join"),
        Command::Claim { .. } => Some("claim"),
        Command::Task { cmd } => Some(match cmd {
            TaskCmd::Create { .. } => "task.create",
            TaskCmd::Claim { .. } => "task.claim",
            TaskCmd::Join { .. } => "task.join",
            TaskCmd::Leave { .. } => "task.leave",
            TaskCmd::Assign { .. } => "task.assign",
            TaskCmd::Start { .. } => "task.start",
            TaskCmd::Block { .. } => "task.block",
            TaskCmd::Submit { .. } => "task.submit",
            TaskCmd::Review { .. } => "task.review",
            TaskCmd::Reject { .. } => "task.reject",
            TaskCmd::Complete { .. } => "task.complete",
            TaskCmd::Cancel { .. } => "task.cancel",
            TaskCmd::Delete { .. } => "task.delete",
            TaskCmd::Release { .. } => "task.release",
            TaskCmd::Transfer { .. } => "task.transfer",
            TaskCmd::Depend { .. } => "task.depend",
            TaskCmd::Undepend { .. } => "task.undepend",
            TaskCmd::Append { .. } => "task.append",
            TaskCmd::Update { .. } => "task.update",
            TaskCmd::Note { .. } => "task.note",
            TaskCmd::Say { .. } => "task.say",
            // 心跳不带幂等键：它只是把时间顶住，重放一次没有副作用
            TaskCmd::Beat { .. }
            | TaskCmd::Rounds { .. }
            | TaskCmd::History { .. }
            | TaskCmd::List { .. }
            | TaskCmd::Available { .. }
            | TaskCmd::Deps { .. }
            | TaskCmd::Show { .. }
            | TaskCmd::Tree { .. } => return None,
        }),
        Command::Note { cmd } => match cmd {
            NoteCmd::Add { .. } => Some("note.add"),
            NoteCmd::Triage { .. } => Some("note.triage"),
            NoteCmd::List { .. } => None,
        },
        Command::Milestone { cmd } => match cmd {
            MilestoneCmd::Create { .. } => Some("milestone.create"),
            MilestoneCmd::Lock { .. } => Some("milestone.lock"),
            MilestoneCmd::Unlock { .. } => Some("milestone.unlock"),
            MilestoneCmd::List { .. } | MilestoneCmd::Show { .. } => None,
        },
        Command::Pit { cmd } => match cmd {
            PitCmd::Add { .. } => Some("pit.add"),
            PitCmd::Resolve { .. } => Some("pit.resolve"),
            PitCmd::Reopen { .. } => Some("pit.reopen"),
            PitCmd::List { .. } | PitCmd::Show { .. } => None,
        },
        Command::Msg { cmd } => match cmd {
            MsgCmd::Send { .. } => Some("msg.send"),
            MsgCmd::Reply { .. } => Some("msg.reply"),
            MsgCmd::Decline { .. } => Some("msg.decline"),
            MsgCmd::Close { .. } => Some("msg.close"),
            MsgCmd::Ack { .. } => Some("msg.ack"),
            MsgCmd::Resolve { .. } => Some("msg.resolve"),
            MsgCmd::List { .. } => None,
            MsgCmd::Show { .. } => None,
        },
        Command::Decision { cmd } => match cmd {
            DecisionCmd::Propose { .. } => Some("decision.propose"),
            DecisionCmd::Accept { .. } => Some("decision.accept"),
            DecisionCmd::Reject { .. } => Some("decision.reject"),
            DecisionCmd::List { .. } | DecisionCmd::Export { .. } => None,
        },
        Command::Import { .. } => Some("import"),
        _ => None,
    }
}

fn dispatch(cli: &Cli) -> Result<Report> {
    match &cli.command {
        Command::Init { name, path } => cmd_init(name.as_deref(), path.as_deref()),
        Command::Join { name, platform, role, capabilities, rotate } => {
            cmd_join(cli, name, platform.as_deref(), role.as_deref(), capabilities.as_deref(), *rotate)
        }
        Command::Claim { role } => cmd_claim(cli, role),
        Command::Whoami => cmd_whoami(cli),
        Command::Agents => cmd_agents(cli),
        Command::Schema => cmd_schema(cli),
        Command::Access => cmd_access(),
        Command::Render { check, tasks_only } => cmd_render(cli, *check, *tasks_only),
        Command::Task { cmd } => cmd_task(cli, cmd),
        Command::Milestone { cmd } => cmd_milestone(cli, cmd),
        Command::Pit { cmd } => cmd_pit(cli, cmd),
        Command::Note { cmd } => cmd_note(cli, cmd),

        Command::Msg { cmd } => cmd_msg(cli, cmd),
        Command::Event { cmd } => cmd_event(cli, cmd),
        Command::Inbox => cmd_inbox(cli),
        Command::Export { out, compact } => cmd_export(cli, out.as_deref(), *compact),
        Command::Import { input, mode, force } => cmd_import(cli, input, mode, *force),
        Command::Next => cmd_next(cli),
        Command::Mode { action } => cmd_mode(cli, action.as_ref()),
        Command::Focus { action } => cmd_focus(cli, action.as_ref()),
        Command::Steward { action } => cmd_steward(cli, action.as_ref()),
        Command::Tick { dry_run } => cmd_tick(cli, *dry_run),
        Command::Board => cmd_board(cli),
        Command::Off { reason } => cmd_off(cli, reason.as_deref()),
        Command::On => cmd_on(cli),
        Command::Context { task, budget } => cmd_context(cli, task.as_deref(), *budget),
        Command::Decision { cmd } => cmd_decision(cli, cmd),
        Command::Gc { idempotency_days } => cmd_gc(cli, *idempotency_days),
        Command::Update { cmd } => cmd_update(cmd),
        // 走到这里说明是被 batch 段里又写了 batch，run_batch 已经拦过一次
        Command::Batch { .. } => Err(AppError::new(ErrorCode::Usage, "batch 不能再套 batch")),
        Command::Tui => cmd_tui(cli),
        Command::Wait { timeout, interval, from, task, event_type, from_cursor, follow } => cmd_wait(
            cli,
            timeout,
            interval,
            from.as_deref(),
            task.as_deref(),
            event_type.as_deref(),
            *from_cursor,
            *follow,
        ),
    }
}

fn project_ctx(cli: &Cli) -> Result<ProjectCtx> {
    let root = project::resolve_root(cli.project.as_deref())?;
    let config = project::load_config(&root)?;
    Ok(ProjectCtx {
        root,
        project_id: config.project.id.clone(),
        project_name: config.project.name.clone(),
        config,
    })
}

fn open_db(ctx: &ProjectCtx) -> Result<Connection> {
    // 换了新二进制、库还是旧版本时也要能跑：读命令同样会走到这儿，
    // 顺手补一次迁移（幂等，已经最新时只多一次 pragma 读）
    db::open_migrated(&project::db_path(&ctx.root))
}

fn authenticate(conn: &Connection, ctx: &ProjectCtx, cli: &Cli) -> Result<agents::Agent> {
    auth::authenticate(conn, &ctx.project_id, cli.agent.as_deref())
}

// ---------------------------------------------------------------- init

fn cmd_init(name: Option<&str>, path: Option<&std::path::Path>) -> Result<Report> {
    let root: PathBuf = match path {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir()?,
    };

    let outcome = project::init(&root, name)?;

    let mut text = String::new();
    text.push_str(&format!("项目: {} ({})\n", outcome.name, outcome.project_id));
    text.push_str(&format!("根目录: {}\n", outcome.root.display()));
    text.push_str(&format!("schema 版本: v{}", outcome.schema_version));
    if !outcome.applied_migrations.is_empty() {
        let applied: Vec<String> =
            outcome.applied_migrations.iter().map(|v| format!("v{v}")).collect();
        text.push_str(&format!("（本次应用 {}）", applied.join(", ")));
    }
    text.push('\n');
    if !outcome.created.is_empty() {
        text.push_str(&format!("新建: {}\n", outcome.created.join(", ")));
    }
    if !outcome.skipped.is_empty() {
        text.push_str(&format!("已存在: {}\n", outcome.skipped.join(", ")));
    }
    text.push_str("下一步: team join --name <agent-name>");

    let data = json!({
        "project": {
            "id": outcome.project_id,
            "name": outcome.name,
            "root": outcome.root.to_string_lossy(),
        },
        "schema_version": outcome.schema_version,
        "applied_migrations": outcome.applied_migrations,
        "created": outcome.created,
        "skipped": outcome.skipped,
    });

    Ok(Report { text, data })
}

// ---------------------------------------------------------------- identity

fn cmd_join(
    cli: &Cli,
    name: &str,
    platform: Option<&str>,
    role: Option<&str>,
    capabilities: Option<&str>,
    rotate: bool,
) -> Result<Report> {
    identity::validate_name(name)?;
    if let Some(platform) = platform {
        identity::validate_platform(platform)?;
    }
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;

    let caps: Vec<String> = capabilities
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let (agent, action) = match agents::find_by_name(&tx, name)? {
        Some(existing) => {
            let stored_hash: String = tx.query_row(
                "SELECT token_hash FROM agents WHERE id = ?1",
                rusqlite::params![existing.id],
                |r| r.get(0),
            )?;

            // 花名不变、平台可以补记：先 join 再想起来写 --platform 也能纠正
            if let Some(platform) = platform {
                agents::set_platform(&tx, &existing.id, platform)?;
            }

            if rotate || !identity::has_token(&ctx.project_id, name) {
                let token = identity::new_token();
                identity::write_token(&ctx.project_id, name, &token)?;
                agents::set_token_hash(&tx, &existing.id, &identity::hash_token(&token))?;
                (existing, "凭证已重新签发")
            } else {
                // 已有凭证：必须与库内 hash 对得上，否则视为串了身份
                let token = identity::read_token(&ctx.project_id, name)?;
                if identity::hash_token(&token) != stored_hash {
                    return Err(AppError::new(
                        ErrorCode::AuthFailed,
                        format!("本机 {name} 的凭证与项目记录不一致，如确需换发请加 --rotate"),
                    ));
                }
                (existing, "已存在，复用原凭证")
            }
        }
        None => {
            let token = identity::new_token();
            let agent = agents::create(&tx, name, platform, role, &caps, &identity::hash_token(&token))?;
            identity::write_token(&ctx.project_id, name, &token)?;
            (agent, "已注册并颁发凭证")
        }
    };

    // 平台/角色可能在上面被补记过，重新读一次，别把旧值回给调用方
    let agent = agents::find_by_id(&tx, &agent.id)?.unwrap_or(agent);

    // 这里不再写"本机默认身份"：同机多 agent 时，任何默认身份都会把别人的
    // 写命令记到自己头上。身份由调用方每次显式声明。
    if action.starts_with("已注册") {
        events::append(
            &tx,
            "AGENT_JOINED",
            &agent.id,
            "agent",
            &agent.id,
            json!({"name": agent.name, "platform": agent.platform, "role": agent.role}),
        )?;
    }
    tx.commit()?;

    let token_file = identity::token_path(&ctx.project_id, name)?;
    let text = format!(
        "Agent: {} ({})\n平台: {}\n状态: {}\n角色: {}\n凭证: {}\n{}\n用法: team --agent {} <命令>  或  export TEAM_AGENT_ID={}\n首屏: 先 team board 看一眼——当前目标、谁卡着、待定性备注都在那一屏",
        agent.name,
        agent.id,
        agent.platform.clone().unwrap_or_else(|| "-".to_string()),
        agent.status,
        agent.role.clone().unwrap_or_else(|| "-".to_string()),
        token_file.display(),
        action,
        agent.name,
        agent.name
    );

    let data = json!({
        "agent": agent,
        "credential_path": token_file.to_string_lossy(),
        "action": action,
    });

    Ok(Report { text, data })
}

fn cmd_claim(cli: &Cli, role: &str) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    agents::set_role(&tx, &actor.id, role)?;
    events::append(
        &tx,
        "AGENT_ROLE_CLAIMED",
        &actor.id,
        "agent",
        &actor.id,
        json!({"role": role}),
    )?;
    tx.commit()?;

    let text = format!("{} 现在担任角色: {role}", actor.name);
    let data = json!({"agent_id": actor.id, "name": actor.name, "role": role});
    Ok(Report { text, data })
}

fn cmd_whoami(cli: &Cli) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;

    let text = format!(
        "项目: {}\n项目 ID: {}\nAgent: {} ({})\n平台: {}\n角色: {}\n状态: {}",
        ctx.project_name,
        ctx.project_id,
        actor.name,
        actor.id,
        actor.platform.clone().unwrap_or_else(|| "-".to_string()),
        actor.role.clone().unwrap_or_else(|| "-".to_string()),
        actor.status
    );

    let data = json!({
        "project": {"id": ctx.project_id, "name": ctx.project_name, "root": ctx.root.to_string_lossy()},
        "agent": actor,
    });

    Ok(Report { text, data })
}

/// 下班的人自己动手时的提醒。不拦——他可能只是忘了 `team on`，
/// 但状态和事实不一致这件事本身要说出来。
fn off_duty_nudge(actor: &agents::Agent) -> String {
    match actor.duty_note().filter(|_| actor.is_off_duty()) {
        Some(note) => format!("\n⚠ 你还在下班状态（{note}），忙完记得 team on"),
        None => String::new(),
    }
}

fn cmd_agents(cli: &Cli) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let list = agents::list(&conn)?;
    let now = now_ts();

    let mut text = String::new();
    text.push_str(&format!(
        "{:<16} {:<14} {:<10} {:<10} {:<12} {}\n",
        "名字", "平台", "角色", "状态", "最近活跃", "说明"
    ));
    for agent in &list {
        // 状态列：意愿优先（off），再看观测（offline），最后是自报值
        text.push_str(&format!(
            "{:<16} {:<14} {:<10} {:<10} {:<12} {}\n",
            agent.name,
            agent.platform.clone().unwrap_or_else(|| "-".to_string()),
            agent.role.clone().unwrap_or_else(|| "-".to_string()),
            agent.status_label(now),
            util::ago(agent.last_seen_at),
            agent.duty_note().unwrap_or_default()
        ));
    }
    if list.is_empty() {
        text.push_str("暂无 Agent，先执行 team join --name <name> --platform <doubao|claude-code|codex>");
    }

    let data = json!({
        "agents": list.iter().map(|a| {
            json!({
                "id": a.id, "name": a.name, "platform": a.platform, "role": a.role,
                "status": a.status_label(now),
                "off_duty": a.is_off_duty(),
                "off_duty_at": a.off_duty_at,
                "off_duty_reason": a.off_duty_reason,
                "last_seen_at": a.last_seen_at,
            })
        }).collect::<Vec<_>>(),
    });

    Ok(Report { text: text.trim_end().to_string(), data })
}

// ---------------------------------------------------------------- tui

/// 只读看板。刻意不走 `open_db`（它会迁移、写库），也不用 `authenticate`
/// （它会 touch last_seen）—— 观察者不能因为看了一眼就变成参与者。
fn cmd_tui(cli: &Cli) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    tui::run(&project::db_path(&ctx.root), &ctx.project_name)?;
    // 界面自己就是输出，退出后不再打印任何东西
    Ok(Report { text: String::new(), data: json!({ "tui": "closed" }) })
}

// ---------------------------------------------------------------- schema

fn cmd_schema(cli: &Cli) -> Result<Report> {
    let root = project::resolve_root(cli.project.as_deref())?;
    let conn = db::open_readonly(&project::db_path(&root))?;

    let version = db::migrate::current_version(&conn)?;
    let tables = db::table_names(&conn)?;
    let triggers = db::trigger_names(&conn)?;

    let mut rows = Vec::new();
    for table in &tables {
        let count = db::row_count(&conn, table)?;
        rows.push((table.clone(), count));
    }

    let mut text = format!("schema 版本: v{version}\n表 ({})：\n", rows.len());
    for (name, count) in &rows {
        text.push_str(&format!("  {name:<22} {count:>6} 行\n"));
    }
    if !triggers.is_empty() {
        text.push_str(&format!("触发器: {}", triggers.join(", ")));
    }

    let data = json!({
        "schema_version": version,
        "tables": rows
            .iter()
            .map(|(name, count)| json!({"name": name, "rows": count}))
            .collect::<Vec<_>>(),
        "triggers": triggers,
    });

    Ok(Report { text: text.trim_end().to_string(), data })
}

// ---------------------------------------------------------------- access

/// 纯粹把身份矩阵打出来：哪条命令必须有身份，哪条不用。
fn cmd_access() -> Result<Report> {
    let mut text = String::new();
    for (label, need) in [
        ("必须", IdentityNeed::Required),
        ("可选", IdentityNeed::Optional),
        ("不需要", IdentityNeed::NotNeeded),
    ] {
        let rows: Vec<&(&str, IdentityNeed, &str)> =
            ACCESS_ROWS.iter().filter(|(_, n, _)| *n == need).collect();
        text.push_str(&format!("{label}身份（{}）\n", rows.len()));
        for (name, _, note) in rows {
            text.push_str(&format!("  team {:<18} {}\n", name, note));
        }
        text.push('\n');
    }
    text.push_str(
        "记法：required 缺了身份直接报 AUTH_FAILED；optional 有身份就顺手带上「我的」视角；\n\
         not-needed 压根不看身份——join / init 走这里，所以不存在「先有身份才能建身份」。",
    );

    let data = json!({
        "commands": ACCESS_ROWS
            .iter()
            .map(|(name, need, note)| json!({
                "command": format!("team {name}"),
                "identity": need.as_str(),
                "note": note,
            }))
            .collect::<Vec<_>>(),
    });

    Ok(Report { text: text.trim_end().to_string(), data })
}

// ---------------------------------------------------------------- render

fn cmd_render(cli: &Cli, check: bool, tasks_only: bool) -> Result<Report> {
    let root = project::resolve_root(cli.project.as_deref())?;

    if check {
        let mismatch = docs::first_mismatch(&root)?;
        let current = mismatch.is_none();
        let text = if current {
            "TASKS.md 是最新的".to_string()
        } else {
            let (expected, actual) = mismatch.unwrap();
            // 只报第一处：够定位了，全量 diff 反而淹没人
            format!(
                "TASKS.md 已过期，跑一次 team render 重算\n  期望: {expected}\n  实际: {actual}"
            )
        };
        return Ok(Report {
            text,
            data: json!({"up_to_date": current}),
        });
    }

    if tasks_only {
        let path = docs::render_tasks(&root)?;
        return Ok(Report {
            text: format!("已重写 {}", path.display()),
            data: json!({ "tasks_md": path.to_string_lossy() }),
        });
    }

    let outcome = docs::render(&root)?;
    let text = format!(
        "已重写 {}\n{} {}",
        outcome.tasks_md.display(),
        outcome.readme_md.display(),
        if outcome.readme_rewritten { "（内容有更新）" } else { "（已是最新）" }
    );
    Ok(Report {
        text,
        data: json!({
            "tasks_md": outcome.tasks_md.to_string_lossy(),
            "readme_md": outcome.readme_md.to_string_lossy(),
            "readme_rewritten": outcome.readme_rewritten,
        }),
    })
}

// ---------------------------------------------------------------- tasks

fn cmd_task(cli: &Cli, cmd: &TaskCmd) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    // 读命令允许匿名（看整块看板、看单卡、看依赖）；写命令一律要求身份，缺了就拒
    let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;

    match cmd {
        TaskCmd::Create { title, role, priority, description, acceptance, parent, milestone, review_mode } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            // 审核方式不给就按当前模式取默认：单人模式没人替你验，默认 self；
            // 其余默认 cross。模式是软约束，这里只是改默认值，显式传参永远优先。
            let (effective, _, _) = mode::effective(&conn, Some(&actor.id))?;
            let (review_mode, from_default) = match review_mode.as_deref() {
                Some(value) => (value.to_string(), false),
                None => (effective.review_default().to_string(), true),
            };
            let task = tasks::create(
                &mut conn,
                actor,
                &tasks::NewTask {
                    title,
                    role: role.as_deref(),
                    priority,
                    description,
                    acceptance: acceptance.as_slice(),
                    parent: parent.as_deref(),
                    milestone: milestone.as_deref(),
                    review_mode: &review_mode,
                },
            )?;
            let lead = match (&task.parent_code, &task.milestone_code) {
                (Some(parent), _) => format!("已创建 {} · {} 的子任务", task.code, parent),
                (None, Some(ms)) => format!("已创建 {} · 归入 {ms}", task.code),
                (None, None) => format!("已创建 {}", task.code),
            };
            // 只有单人模式的默认值和以前不一样，值得说一句；其余照旧，不刷屏
            let lead = if from_default && effective == mode::Mode::Solo {
                format!("{lead}（单人模式，默认自己验）")
            } else {
                lead
            };
            Ok(single_task_report(lead, &task))
        }
        TaskCmd::List { status, mine, participating, role, milestone } => {
            if *participating {
                let actor = auth::require_identity(&identity, &ctx.project_id)?;
                let items = tasks::participating(&conn, actor)?;
                return Ok(task_list_report(&items));
            }
            let assignee = if *mine {
                Some(auth::require_identity(&identity, &ctx.project_id)?.name.clone())
            } else {
                None
            };
            let mut items =
                tasks::list(&conn, status.as_deref(), assignee.as_deref(), role.as_deref())?;
            if let Some(reference) = milestone {
                let ms = milestones::get(&conn, reference)?;
                items.retain(|t| t.milestone_id.as_deref() == Some(ms.id.as_str()));
            }
            Ok(task_list_report(&items))
        }
        TaskCmd::Tree { task } => {
            let root = tasks::get(&conn, task)?;
            task_tree_report(&conn, &root)
        }
        TaskCmd::Available { explain } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let mut ready = Vec::new();
            // 被硬依赖挡着的先收着：不给解释的话，人只会看到「卡凭空少了几张」，
            // 然后自己脑补出「死锁」，转头去抢上游的活——这正是要避免的
            let mut parked: Vec<(Task, Vec<deps::Dependency>)> = Vec::new();
            for task in tasks::available_for(&conn, actor)? {
                let blockers = deps::blockers(&conn, &task.id)?;
                if blockers.is_empty() {
                    ready.push(task);
                } else if *explain {
                    parked.push((task, blockers));
                }
            }

            let mut report = task_list_report(&ready);
            if !*explain {
                return Ok(report);
            }
            // 一张都领不了时说「无匹配任务」，再加上下面那段被挡清单，读起来像自相矛盾
            if ready.is_empty() {
                report.text = "可认领 0 张".to_string();
            }

            // 带了 --explain 就一定带 blocked 字段，空也带：
            // 调用方不该为了「有没有被挡的卡」写两条分支
            let parked_json: Vec<Value> = parked
                .iter()
                .map(|(task, blockers)| json!({ "task": task, "blockers": blockers }))
                .collect();
            if let Some(map) = report.data.as_object_mut() {
                map.insert("blocked".to_string(), json!(parked_json));
            }
            if parked.is_empty() {
                return Ok(report);
            }

            let mut text = report.text;
            text.push_str(&format!(
                "\n\n被硬依赖挡着 {} 张（没算进可认领）\n",
                parked.len()
            ));
            for (task, blockers) in &parked {
                let upstream = blockers
                    .iter()
                    .map(|d| {
                        format!(
                            "{} [{}] {} ({})",
                            d.depends_on_code,
                            d.dependency_type,
                            d.depends_on_title,
                            d.depends_on_status
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("、");
                text.push_str(&format!("  {} ← {upstream}\n", task.code));
                if let Some(first) = blockers.first() {
                    text.push_str(&format!(
                        "    形状已定、可以并行就先改依赖：team task undepend {} {} && \
                         team task depend {} {} --type interface\n",
                        task.code, first.depends_on_code, task.code, first.depends_on_code
                    ));
                }
            }
            text.push_str("\ninterface 类型只表示「接口形状已定，上下游可以同时开工」，不占可认领名额；\nclaim 本身不校验依赖，看到这张表不等于不能领，只是没人告诉你理由。");

            report.text = text;
            Ok(report)
        }
        TaskCmd::Show { task } => {
            let t = tasks::get(&conn, task)?;
            Ok(task_show_report(&conn, &t, identity.as_ref()))
        }
        TaskCmd::Join { task, role } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::join_task(&mut conn, actor, task, role.as_deref())?;
            Ok(single_task_report(
                format!("{} 已加入 {} 的协作", actor.display(), t.code),
                &t,
            ))
        }
        TaskCmd::Leave { task, member } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::leave_task(&mut conn, actor, task, member.as_deref())?;
            let who = member.clone().unwrap_or_else(|| actor.name.clone());
            Ok(single_task_report(format!("{who} 已退出 {}", t.code), &t))
        }
        TaskCmd::Claim { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Claim, None)?;
            let mut report = single_task_report(format!("{} 已认领 {}", actor.name, t.code), &t);
            report.text.push_str(&off_duty_nudge(actor));
            Ok(report)
        }
        TaskCmd::Assign { task, to, force } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::assign(&mut conn, actor, task, to, *force)?;
            Ok(single_task_report(format!("{} 已指派给 {}", t.code, to), &t))
        }
        TaskCmd::Start { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Start, None)?;
            let mut report = single_task_report(format!("{} 开始执行 {}", actor.name, t.code), &t);
            report.text.push_str(&off_duty_nudge(actor));
            Ok(report)
        }
        TaskCmd::Block { task, reason } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Block, Some(reason))?;
            let mut text = format!("{} 已阻塞 {}", t.code, t.title);
            // 提了别的任务号却没登记依赖：给 depend 提示（不自动登记）
            for hint in deps::block_reference_hints(&conn, &t)? {
                text.push('\n');
                text.push_str(&hint);
            }
            Ok(single_task_report(text, &t))
        }
        TaskCmd::Submit { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Submit, None)?;
            Ok(single_task_report(format!("{} 已提交 {}", actor.name, t.code), &t))
        }
        TaskCmd::Review { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Review, None)?;
            Ok(single_task_report(format!("{} 进入审核", t.code), &t))
        }
        TaskCmd::Reject { task, reason } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Reject, Some(reason))?;
            Ok(single_task_report(format!("{} 被打回", t.code), &t))
        }
        TaskCmd::Complete { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Complete, None)?;
            Ok(single_task_report(format!("{} 已完成", t.code), &t))
        }
        TaskCmd::Cancel { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Cancel, None)?;
            Ok(single_task_report(format!("{} 已取消", t.code), &t))
        }
        TaskCmd::Delete { task, reason, purge_events } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let gone = tasks::delete(&mut conn, actor, task, reason, *purge_events)?;
            let tail = if gone.purged_events > 0 {
                format!("，连同 {} 条事件一起物理删除", gone.purged_events)
            } else {
                "，原事件保留并补一条墓碑".to_string()
            };
            let text = format!(
                "已删除 {} · {}\n状态 {} · 创建者 {} · 负责人 {}{}",
                gone.code,
                gone.title,
                gone.status,
                gone.created_by_name.clone().unwrap_or_else(|| "-".to_string()),
                gone.assignee_name.clone().unwrap_or_else(|| "待认领".to_string()),
                tail
            );
            Ok(Report { text, data: json!({ "deleted_task": gone }) })
        }
        TaskCmd::Release { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::apply(&mut conn, actor, task, Op::Release, None)?;
            Ok(single_task_report(format!("{} 已释放回待认领", t.code), &t))
        }
        TaskCmd::Transfer { task, to, reason } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::transfer(&mut conn, actor, task, to, reason)?;
            Ok(single_task_report(
                format!("{} 已转给 {} · 原因：{}（原负责人已收到通知）", t.code, to, reason),
                &t,
            ))
        }
        TaskCmd::Beat { task } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::beat(&mut conn, actor, task)?;
            let until = t
                .lease_expires_at
                .map(|at| format!("租约{}", util::left(at)))
                .unwrap_or_else(|| "租约已续上".to_string());
            Ok(Report {
                text: format!("{} {until}\n跑别的命令也算一次心跳，别忘了", t.code),
                data: json!({ "task": t }),
            })
        }
        TaskCmd::Append { task, what } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::append(&mut conn, actor, task, what)?;
            let mut text = format!(
                "{} 第 {} 轮：{}\n当前状态 {} · 负责人 {}",
                t.code,
                t.round,
                what.trim(),
                t.status,
                t.assignee_display()
            );
            if t.round > tasks::APPEND_WARN_ROUND {
                text.push_str(&format!("\n这张卡已经 {} 轮了：{APPEND_WARN_HINT}", t.round));
            }
            Ok(Report { text, data: json!({ "task": t }) })
        }
        TaskCmd::Update { task, reason, title, description, acceptance, priority, role, review_mode } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let patch = tasks::TaskPatch {
                title: title.as_deref(),
                description: description.as_deref(),
                acceptance: if acceptance.is_empty() { None } else { Some(acceptance.as_slice()) },
                priority: priority.as_deref(),
                role: role.as_deref(),
                review_mode: review_mode.as_deref(),
            };
            let (t, changes) = tasks::update(&mut conn, actor, task, reason, &patch)?;
            let text = format!(
                "{} → v{} · {}\n理由：{}",
                t.code,
                t.version,
                describe_task_changes(&changes),
                reason.trim()
            );
            Ok(Report { text, data: json!({ "task": t, "version": t.version, "changes": changes }) })
        }
        TaskCmd::History { task, version } => {
            let t = tasks::get(&conn, task)?;
            let entries = tasks::history(&conn, &t)?;
            if let Some(v) = version {
                let entry = entries.iter().find(|e| e.version == *v).ok_or_else(|| {
                    AppError::new(
                        ErrorCode::Usage,
                        format!("{} 没有 v{v}：现有 v1..v{}", t.code, t.version),
                    )
                })?;
                let mut lines = vec![format!(
                    "{} v{} · {} · {} 改 · 理由：{}",
                    t.code,
                    entry.version,
                    util::fmt_utc(entry.changed_at),
                    entry.changed_by_name.clone().unwrap_or_else(|| "-".into()),
                    entry.reason
                )];
                if let Some(s) = entry.snapshot.as_object() {
                    for key in
                        ["title", "description", "role", "priority", "review_mode", "milestone", "parent", "round", "status"]
                    {
                        if let Some(value) = s.get(key) {
                            let shown = match value {
                                Value::Null => "-".to_string(),
                                Value::String(text) => text.clone(),
                                other => other.to_string(),
                            };
                            lines.push(format!("{key}: {shown}"));
                        }
                    }
                    if let Some(Value::Array(items)) = s.get("acceptance") {
                        lines.push(format!("acceptance ({}):", items.len()));
                        for item in items {
                            lines.push(format!("  - {}", item.as_str().unwrap_or("")));
                        }
                    }
                }
                return Ok(Report {
                    text: lines.join("\n"),
                    data: json!({ "task": t, "version": entry }),
                });
            }
            let mut lines = vec![format!(
                "{} · 当前 v{} · 共 {} 个版本（team task history {} --version N 看某一版全文）",
                t.code, t.version, entries.len(), t.code
            )];
            for e in entries.iter().rev() {
                let who = e.changed_by_name.clone().unwrap_or_else(|| "-".into());
                if e.changed.is_empty() {
                    lines.push(format!("  v{}  {}  {}  {}", e.version, util::fmt_utc(e.changed_at), who, e.reason));
                } else {
                    lines.push(format!(
                        "  v{}  {}  {}  改 {} · 理由：{}",
                        e.version,
                        util::fmt_utc(e.changed_at),
                        who,
                        e.changed.join(", "),
                        e.reason
                    ));
                }
            }
            Ok(Report { text: lines.join("\n"), data: json!({ "task": t, "versions": entries }) })
        }
        TaskCmd::Rounds { task } => {
            let t = tasks::get(&conn, task)?;
            let items = tasks::rounds(&conn, &t.id)?;
            let mut lines = vec![format!("{} · {} · 第 {} 轮", t.code, t.title, t.round)];
            for r in &items {
                let mark = if r.status == "open" { "→" } else { " " };
                lines.push(format!("{mark} R{} {}", r.round, r.what));
                lines.push(format!(
                    "      {}{}{}",
                    util::fmt_utc(r.opened_at),
                    r.opened_by.clone().map(|n| format!(" 由 {n} 开")).unwrap_or_default(),
                    r.closed_at.map(|_| " · 已收尾").unwrap_or_default()
                ));
            }
            Ok(Report { text: lines.join("\n"), data: json!({ "task": t, "rounds": items }) })
        }
        TaskCmd::Note { task, body } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let body = read_body(body.as_deref(), "备注正文")?;
            let note = notes::add(&mut conn, actor, task, &body)?;
            Ok(Report {
                text: format!(
                    "备注 #{} 已记在 {} · {}\n它还等着定性（append / newtask / ignore）——不催人，但别当它不存在",
                    note.short, note.task_code, note.body
                ),
                data: json!({ "note": note }),
            })
        }
        TaskCmd::Say { task, body, to, msg_type, subject, expects } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let t = tasks::get(&conn, task)?;
            let body = read_body(body.as_deref(), "消息正文")?;
            let to_name = match to {
                Some(name) => name.clone(),
                None => default_task_recipient(&conn, &t, actor)?,
            };
            let subject = if subject.trim().is_empty() {
                subject_from_body(&body)
            } else {
                subject.clone()
            };
            let outcome = messages::send(
                &mut conn,
                actor,
                &to_name,
                msg_type,
                Some(&t.code),
                &subject,
                &body,
                None,
                expects.as_deref(),
            )?;
            let msg = outcome.message;
            let mut report = message_report(
                format!("已发送 {} · 挂在 {} 下（任务相关人都能看）", msg.code, t.code),
                &msg,
            );
            if let Some(note) = outcome.note {
                report.text.push_str(&format!("\n{note}"));
            }
            Ok(report)
        }
        TaskCmd::Depend { task, depends_on, dep_type } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let th = deadlock::Threshold::from_config(&ctx.config.deadlock);
            let dep = deps::depend(&mut conn, actor, task, depends_on, dep_type, th)?;
            let text = format!(
                "{} 依赖 {}（{}）· 上游状态 {}",
                dep.task_code, dep.depends_on_code, dep.dependency_type, dep.depends_on_status
            );
            Ok(Report { text, data: json!({ "dependency": dep }) })
        }
        TaskCmd::Undepend { task, depends_on } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let text = deps::undepend(&mut conn, actor, task, depends_on)?;
            Ok(Report { text: text.clone(), data: json!({ "result": text }) })
        }
        TaskCmd::Deps { task } => {
            let t = tasks::get(&conn, task)?;
            let items = deps::of_task(&conn, &t.id)?;
            if items.is_empty() {
                return Ok(Report {
                    text: format!("{} 没有依赖", t.code),
                    data: json!({ "dependencies": [] }),
                });
            }
            let text = items
                .iter()
                .map(|d| {
                    format!(
                        "{} ← {:<9} [{:<9}] {} ({})",
                        t.code, d.depends_on_code, d.dependency_type, d.depends_on_title, d.depends_on_status
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Report { text, data: json!({ "dependencies": items }) })
        }
    }
}

fn describe_task_changes(changes: &[tasks::FieldChange]) -> String {
    changes
        .iter()
        .map(|c| match c.field.as_str() {
            "title" => format!(
                "title「{}」→「{}」",
                c.from.as_str().unwrap_or(""),
                c.to.as_str().unwrap_or("")
            ),
            "description" => format!(
                "description {} 字 → {} 字",
                c.from.as_str().map(|s| s.chars().count()).unwrap_or(0),
                c.to.as_str().map(|s| s.chars().count()).unwrap_or(0)
            ),
            "acceptance" => format!(
                "acceptance {} 条 → {} 条",
                c.from.as_array().map(|a| a.len()).unwrap_or(0),
                c.to.as_array().map(|a| a.len()).unwrap_or(0)
            ),
            "priority" => format!(
                "priority {} → {}",
                c.from.as_str().unwrap_or("-"),
                c.to.as_str().unwrap_or("-")
            ),
            "role" => format!(
                "role {} → {}",
                c.from.as_str().unwrap_or("-"),
                c.to.as_str().unwrap_or("-")
            ),
            "review_mode" => format!(
                "review {} → {}",
                c.from.as_str().unwrap_or("-"),
                c.to.as_str().unwrap_or("-")
            ),
            other => format!("{other} 已改"),
        })
        .collect::<Vec<_>>()
        .join("；")
}

fn task_line(task: &Task) -> String {
    let role = task.role.clone().unwrap_or_else(|| "-".to_string());
    let (badge, label) = status_label(&task.status);
    let status = format!("{badge} {label}");
    let reason = match (task.status.as_str(), task.block_reason.as_ref()) {
        ("blocked", Some(r)) => format!("  // {r}"),
        _ => String::new(),
    };
    // 参与者跟在标题后面，一眼能看出谁在一起干
    let crew = if task.participants.is_empty() {
        String::new()
    } else {
        let names: Vec<String> = task.participants.iter().map(|p| p.display()).collect();
        format!("  ⊕{}", names.join(","))
    };
    // 归属与分叉：挂在谁下面、归哪个里程碑、拆了几个子任务、审不审
    let tree = match (&task.parent_code, &task.milestone_code) {
        (Some(parent), Some(ms)) => format!("  ↳{parent} #{ms}"),
        (Some(parent), None) => format!("  ↳{parent}"),
        (None, Some(ms)) => format!("  #{ms}"),
        (None, None) => String::new(),
    };
    let kids = if task.subtask_total == 0 {
        String::new()
    } else {
        format!("  ⊟{}/{}", task.subtask_total - task.subtask_open, task.subtask_total)
    };
    let review = match task.review_mode.as_str() {
        "self" => "  ✍自审".to_string(),
        "auto" => "  ⚡直过".to_string(),
        _ => String::new(),
    };
    format!(
        "{}{}{}{}{}{}{}{}{}{}",
        util::pad_to(&task.code, 10),
        util::pad_to(&status, 16),
        util::pad_to(&task.priority, 8),
        util::pad_to(&role, 12),
        util::pad_to(&task.assignee_display(), 20),
        task.title,
        crew,
        tree,
        kids,
        review + &reason
    )
}

/// 子树：父任务在上，子任务缩进挂在下面，能一眼看出"还差哪几块"
fn task_tree_report(conn: &rusqlite::Connection, root: &Task) -> Result<Report> {
    let mut lines = vec![task_line(root)];
    let mut flat: Vec<Value> = vec![json!(root)];
    let mut open_total = 0i64;
    let mut total = 0i64;

    fn walk(
        conn: &rusqlite::Connection,
        parent_id: &str,
        depth: usize,
        lines: &mut Vec<String>,
        flat: &mut Vec<Value>,
        open_total: &mut i64,
        total: &mut i64,
    ) -> Result<()> {
        for child in tasks::subtasks(conn, parent_id)? {
            *total += 1;
            if !matches!(child.status.as_str(), "completed" | "cancelled") {
                *open_total += 1;
            }
            lines.push(format!(
                "{}{}",
                "  ".repeat(depth),
                task_line(&child)
            ));
            flat.push(json!(child));
            if depth < 8 {
                walk(conn, &child.id, depth + 1, lines, flat, open_total, total)?;
            }
        }
        Ok(())
    }

    walk(conn, &root.id, 1, &mut lines, &mut flat, &mut open_total, &mut total)?;

    let head = if total == 0 {
        format!("{} 没有子任务", root.code)
    } else {
        format!("{} · 子任务 {total} 个，未收尾 {open_total} 个", root.code)
    };
    Ok(Report {
        text: format!("{head}\n{}", lines.join("\n")),
        data: json!({ "task": root, "tree": flat, "subtasks": total, "open_subtasks": open_total }),
    })
}

fn status_label(status: &str) -> (&'static str, &'static str) {
    match status {
        "available" => ("⏳", "待认领"),
        "claimed" => ("📌", "已认领"),
        "in_progress" => ("🚀", "进行中"),
        "blocked" => ("🛑", "阻塞"),
        "submitted" => ("👀", "待审核"),
        "reviewing" => ("🔍", "审核中"),
        "completed" => ("✅", "已完成"),
        "cancelled" => ("⚪", "已取消"),
        _ => ("•", "未知"),
    }
}

fn single_task_report(lead: String, task: &Task) -> Report {
    Report {
        text: format!("{lead}\n{}", task_line(task)),
        data: json!({ "task": task }),
    }
}

/// 任务讨论默认收件人：负责人 → 创建者 → 主理人（跳过自己）。
fn default_task_recipient(
    conn: &rusqlite::Connection,
    task: &Task,
    actor: &agents::Agent,
) -> Result<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(id) = &task.assignee {
        candidates.push(id.clone());
    }
    candidates.push(task.created_by.clone());
    if let Ok(Some(id)) = steward::steward_id(conn) {
        candidates.push(id);
    }
    for id in candidates {
        if id != actor.id {
            if let Some(agent) = agents::find_by_id(conn, &id)? {
                return Ok(agent.name);
            }
        }
    }
    Err(AppError::new(
        ErrorCode::Usage,
        format!("{} 只有你自己，没有可发的人；用 --to 指定收件人", task.code),
    ))
}

/// 没给 subject 时，拿正文首行当主题（最多 30 字）。
fn subject_from_body(body: &str) -> String {
    let line = body.lines().next().unwrap_or("").trim();
    let short: String = line.chars().take(30).collect();
    if short.chars().count() < line.chars().count() {
        format!("{short}…")
    } else {
        short
    }
}

fn task_show_report(
    conn: &rusqlite::Connection,
    task: &Task,
    actor: Option<&agents::Agent>,
) -> Report {
    let mut text = String::new();
    let mut discussion: Vec<messages::Message> = Vec::new();
    let mut discussion_total: i64 = 0;
    text.push_str(&format!("{}  {}\n", task.code, task.title));
    text.push_str(&format!(
        "状态 {} · 优先级 {} · 角色 {} · 负责人 {}\n",
        status_label(&task.status).1,
        task.priority,
        task.role.clone().unwrap_or_else(|| "不限".into()),
        task.assignee_display()
    ));
    text.push_str(&format!(
        "审核 {} · 归属 {} · 父任务 {}\n",
        match task.review_mode.as_str() {
            "self" => "自己验收（独立任务）",
            "auto" => "提交即完成",
            _ => "他人验收",
        },
        task.milestone_code.clone().unwrap_or_else(|| "无里程碑".into()),
        task.parent_code.clone().unwrap_or_else(|| "无（顶层任务）".into())
    ));
    text.push_str(&format!(
        "版本 v{} · 第 {} 轮（team task history {} 看版本历史）\n",
        task.version, task.round, task.code
    ));
    if let Some(name) = &task.completed_by_name {
        text.push_str(&format!("收尾人 {name}\n"));
    }
    if !task.description.trim().is_empty() {
        text.push_str(&format!("\n{}\n", task.description.trim()));
    }
    if !task.acceptance_criteria.is_empty() {
        text.push_str("\n验收标准:\n");
        for item in &task.acceptance_criteria {
            text.push_str(&format!("  - {item}\n"));
        }
    }
    if let Some(reason) = &task.block_reason {
        text.push_str(&format!("\n阻塞原因: {reason}\n"));
    }

    if task.participants.is_empty() {
        text.push_str("\n参与者: 暂无（team task join <任务> 可以加入）\n");
    } else {
        text.push_str("\n参与者:\n");
        for p in &task.participants {
            text.push_str(&format!(
                "  - {}{}（{}）\n",
                p.display(),
                p.role.clone().map(|r| format!(" · {r}")).unwrap_or_default(),
                util::ago(p.joined_at)
            ));
        }
    }

    if let Ok(deps_list) = deps::of_task(conn, &task.id) {
        if !deps_list.is_empty() {
            text.push_str("\n依赖:\n");
            for d in &deps_list {
                text.push_str(&format!(
                    "  - {} [{}] {} ({})\n",
                    d.depends_on_code, d.dependency_type, d.depends_on_title, d.depends_on_status
                ));
            }
        }
    }

    if let Ok(children) = tasks::subtasks(conn, &task.id) {
        if !children.is_empty() {
            text.push_str(&format!("\n子任务 {} 个:\n", children.len()));
            for child in &children {
                text.push_str(&format!(
                    "  - {} [{}] {}\n",
                    child.code,
                    status_label(&child.status).1,
                    child.title
                ));
            }
        }
    }

    // 任务讨论：挂在这张卡下的消息，任务相关人才看得到
    if let Some(actor) = actor {
        if messages::task_related(conn, actor, &task.id).unwrap_or(false) {
            discussion_total = conn
                .query_row(
                    "SELECT COUNT(*) FROM messages WHERE task_id = ?1",
                    rusqlite::params![task.id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            discussion = messages::for_task(conn, &task.id, 10).unwrap_or_default();
            if !discussion.is_empty() {
                text.push_str(&format!(
                    "\n讨论 {} 条（最近 {} 条 · team msg list --task {} 看全部 · team task say {} \"...\" 发言）\n",
                    discussion_total,
                    discussion.len(),
                    task.code,
                    task.code
                ));
                for m in &discussion {
                    let from = m.from_name.clone().unwrap_or_else(|| m.from_agent.clone());
                    let to = m.to_name.clone().unwrap_or_else(|| m.to_agent.clone());
                    text.push_str(&format!(
                        "  {} {} → {} [{}] · {}{}\n",
                        m.code,
                        from,
                        to,
                        m.msg_type,
                        util::ago(m.created_at),
                        if m.closed_at.is_some() { " · 已结案" } else { "" }
                    ));
                    // subject 默认取自正文首行时别再念一遍，免得正文重影
                    let first_line = m.body.trim().lines().next().unwrap_or("").trim();
                    let subject = m.subject.trim();
                    let echoes_body =
                        !subject.is_empty() && first_line.starts_with(subject.trim_end_matches('…'));
                    if !subject.is_empty() && !echoes_body {
                        text.push_str(&format!("    {subject}\n"));
                    }
                    for line in m.body.trim().lines() {
                        text.push_str(&format!("    {line}\n"));
                    }
                }
            }
        }
    }

    if let Ok(history) = conn
        .prepare("SELECT type, created_at FROM events WHERE entity_id = ?1 ORDER BY id DESC LIMIT 8")
        .and_then(|mut stmt| {
            let rows = stmt
                .query_map(rusqlite::params![task.id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    {
        if !history.is_empty() {
            text.push_str("\n近期事件:\n");
            for (kind, ts) in history {
                text.push_str(&format!("  - {kind} · {}\n", util::ago(ts)));
            }
        }
    }

    Report {
        text: text.trim_end().to_string(),
        data: json!({ "task": task, "messages": discussion, "discussion_total": discussion_total }),
    }
}

fn task_list_report(items: &[Task]) -> Report {
    if items.is_empty() {
        return Report { text: "（无匹配任务）".to_string(), data: json!({ "tasks": [] }) };
    }
    let header = format!(
        "{}{}{}{}{}{}",
        util::pad_to("任务", 10),
        util::pad_to("状态", 16),
        util::pad_to("优先级", 8),
        util::pad_to("角色", 12),
        util::pad_to("负责人", 20),
        "标题"
    );
    let body = items.iter().map(task_line).collect::<Vec<_>>().join("\n");
    let text = format!("{header}\n{body}");
    Report { text, data: json!({ "tasks": items }) }
}

// ---------------------------------------------------------------- milestones

fn milestone_line(m: &milestones::Milestone) -> String {
    let lock = if m.is_locked() { "🔒 已锁定" } else { "🔓 开放" };
    let due = m
        .due_at
        .map(|ts| util::fmt_utc(ts).replace(" 00:00 UTC", ""))
        .unwrap_or_else(|| "—".to_string());
    format!(
        "{}  {}  {}  {}  {}  {}",
        util::pad_to(&m.code, 8),
        util::pad_to(lock, 14),
        util::pad_to(&format!("{}/{}", m.task_done, m.task_total), 10),
        util::pad_to(&due, 14),
        util::pad_to(&m.created_by_name.clone().unwrap_or_else(|| "-".into()), 16),
        m.title
    )
}

fn cmd_milestone(cli: &Cli, cmd: &MilestoneCmd) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;

    match cmd {
        MilestoneCmd::Create { title, description, due } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let due_at = match due {
                Some(raw) => Some(util::parse_date(raw).ok_or_else(|| {
                    AppError::new(
                        ErrorCode::Usage,
                        format!("截止日期看不懂：{raw}（写成 2026-12-31，或直接给 Unix 秒）"),
                    )
                })?),
                None => None,
            };
            let m = milestones::create(&mut conn, actor, title, description, due_at)?;
            Ok(Report {
                text: format!("已开里程碑 {}\n{}", m.code, milestone_line(&m)),
                data: json!({ "milestone": m }),
            })
        }
        MilestoneCmd::List { status } => {
            let items = milestones::list(&conn, status.as_deref())?;
            if items.is_empty() {
                return Ok(Report {
                    text: "（没有里程碑）。要防止任务无限拆下去，就先开一个：team milestone create \"标题\""
                        .to_string(),
                    data: json!({ "milestones": [] }),
                });
            }
            let body = items.iter().map(milestone_line).collect::<Vec<_>>().join("\n");
            let header = format!(
                "{}  {}  {}  {}  {}  {}",
                util::pad_to("里程碑", 8),
                util::pad_to("状态", 14),
                util::pad_to("完成/任务", 10),
                util::pad_to("截止", 14),
                util::pad_to("创建者", 16),
                "标题"
            );
            Ok(Report {
                text: format!("{header}\n{body}"),
                data: json!({ "milestones": items }),
            })
        }
        MilestoneCmd::Show { milestone } => {
            let m = milestones::get(&conn, milestone)?;
            let mut text = format!("{}  {}\n", m.code, m.title);
            text.push_str(&format!(
                "状态 {} · 完成 {}/{} · 截止 {} · 创建者 {}\n",
                if m.is_locked() { "已锁定" } else { "开放" },
                m.task_done,
                m.task_total,
                m.due_at.map(util::fmt_utc).unwrap_or_else(|| "—".into()),
                m.created_by_name.clone().unwrap_or_else(|| "-".into())
            ));
            if let Some(name) = &m.locked_by_name {
                text.push_str(&format!(
                    "锁定人 {name} · {}\n",
                    m.locked_at.map(util::ago).unwrap_or_else(|| "—".into())
                ));
            }
            if !m.description.trim().is_empty() {
                text.push_str(&format!("\n{}\n", m.description.trim()));
            }

            let items: Vec<Task> = tasks::list(&conn, None, None, None)?
                .into_iter()
                .filter(|t| t.milestone_id.as_deref() == Some(m.id.as_str()))
                .collect();
            if items.is_empty() {
                text.push_str("\n任务: 暂无\n");
            } else {
                text.push_str(&format!("\n任务 {} 个:\n", items.len()));
                for task in &items {
                    text.push_str(&format!("  {}\n", task_line(task)));
                }
            }
            if m.is_locked() {
                text.push_str("\n> 已锁定：这个范围内不再接受新任务与新子任务。要解锁请 team milestone unlock\n");
            }
            Ok(Report { text: text.trim_end().to_string(), data: json!({ "milestone": m, "tasks": items }) })
        }
        MilestoneCmd::Lock { milestone, reason } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let m = milestones::set_locked(&mut conn, actor, milestone, true, reason.as_deref())?;
            Ok(Report {
                text: format!(
                    "🔒 {} 已锁定 · 完成 {}/{} · 这个范围不再接受新任务与新子任务\n{}",
                    m.code,
                    m.task_done,
                    m.task_total,
                    milestone_line(&m)
                ),
                data: json!({ "milestone": m }),
            })
        }
        MilestoneCmd::Unlock { milestone } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let m = milestones::set_locked(&mut conn, actor, milestone, false, None)?;
            Ok(Report {
                text: format!("🔓 {} 已解锁，可以继续加任务\n{}", m.code, milestone_line(&m)),
                data: json!({ "milestone": m }),
            })
        }
    }
}

// ---------------------------------------------------------------- pits

fn pit_line(p: &pits::Pit, limit: usize) -> String {
    let status = if p.status == "open" { "🕳 未填" } else { "✅ 已填" };
    let task = p.task_code.clone().unwrap_or_else(|| "-".to_string());
    let author = p.created_by_name.clone().unwrap_or_else(|| "-".to_string());
    format!(
        "{}  {}  {}  {}  {}  {}",
        util::pad_to(&p.code, 8),
        util::pad_to(status, 8),
        util::pad_to(&task, 10),
        util::pad_to(&author, 14),
        util::pad_to(&format!("{}/{}", p.body_chars(), limit), 9),
        p.title
    )
}

fn cmd_pit(cli: &Cli, cmd: &PitCmd) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    let limits = project::load_config(&ctx.root)?.limits;
    let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;

    match cmd {
        PitCmd::Add { title, body, task, tags } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let body = read_body(body.as_deref(), "坑的正文")?;
            let tags: Vec<String> = tags
                .as_deref()
                .map(|raw| {
                    raw.split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let pit = pits::add(
                &mut conn,
                actor,
                title,
                &body,
                &tags,
                task.as_deref(),
                &limits,
            )?;
            Ok(Report {
                text: format!(
                    "已记下 {}（{} 字，上限 {}）\n{}",
                    pit.code,
                    pit.body_chars(),
                    limits.pit_max_chars,
                    pit_line(&pit, limits.pit_max_chars)
                ),
                data: json!({ "pit": pit, "limit": limits.pit_max_chars }),
            })
        }
        PitCmd::List { status, search } => {
            let items = pits::list(&conn, status.as_deref(), search.as_deref())?;
            if items.is_empty() {
                return Ok(Report {
                    text: "（坑板是空的）踩了坑就记一条：team pit add \"一句话说清\" --body \"现象 + 绕法\""
                        .to_string(),
                    data: json!({ "pits": [] }),
                });
            }
            let body = items
                .iter()
                .map(|p| pit_line(p, limits.pit_max_chars))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Report {
                text: format!("坑 {} 条（每条正文上限 {} 字）\n{body}", items.len(), limits.pit_max_chars),
                data: json!({ "pits": items }),
            })
        }
        PitCmd::Show { pit } => {
            let p = pits::get(&conn, pit)?;
            let mut text = format!("{}  {}\n", p.code, p.title);
            text.push_str(&format!(
                "状态 {} · 作者 {} · 记于 {} · {} 字\n",
                if p.status == "open" { "未填" } else { "已填" },
                p.created_by_name.clone().unwrap_or_else(|| "-".into()),
                util::ago(p.created_at),
                p.body_chars()
            ));
            if let Some(code) = &p.task_code {
                text.push_str(&format!("关联任务 {code}\n"));
            }
            if !p.tags.is_empty() {
                text.push_str(&format!("标签 {}\n", p.tags.join(", ")));
            }
            text.push_str(&format!("\n{}\n", p.body));
            if let Some(name) = &p.resolved_by_name {
                text.push_str(&format!(
                    "\n填坑人 {name} · {}\n",
                    p.resolved_at.map(util::ago).unwrap_or_else(|| "—".into())
                ));
            }
            Ok(Report { text: text.trim_end().to_string(), data: json!({ "pit": p }) })
        }
        PitCmd::Resolve { pit } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let p = pits::resolve(&mut conn, actor, pit)?;
            Ok(Report {
                text: format!("✅ {} 已标记填坑\n{}", p.code, pit_line(&p, limits.pit_max_chars)),
                data: json!({ "pit": p }),
            })
        }
        PitCmd::Reopen { pit } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let p = pits::reopen(&mut conn, actor, pit)?;
            Ok(Report {
                text: format!("🕳 {} 又打开了\n{}", p.code, pit_line(&p, limits.pit_max_chars)),
                data: json!({ "pit": p }),
            })
        }
    }
}

// ---------------------------------------------------------------- gc

fn cmd_gc(cli: &Cli, idempotency_days: i64) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    // 清幂等键是家政活儿，不落在谁头上；有身份也不影响结果
    let _ = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;

    let removed = idem::purge(&conn, idempotency_days * 86_400)?;
    let left: i64 =
        conn.query_row("SELECT COUNT(*) FROM idempotency", [], |r| r.get(0))?;

    Ok(Report {
        text: format!("清掉 {removed} 条超过 {idempotency_days} 天的幂等键，剩余 {left} 条"),
        data: json!({"removed": removed, "remaining": left}),
    })
}

// ---------------------------------------------------------------- update

fn cmd_update(cmd: &UpdateCmd) -> Result<Report> {
    match cmd {
        UpdateCmd::Check { path, manifest, online, repo } => {
            let repo = update::repo_name(repo.as_deref());
            let opts = update::CheckOpts {
                extra: path,
                manifest: manifest.as_deref(),
                online: *online,
                repo: &repo,
            };
            let outcome = update::check(&opts)?;
            Ok(Report { text: outcome.text, data: outcome.data })
        }
        UpdateCmd::Apply { to, manifest, repo, dry_run, force } => {
            let repo = update::repo_name(repo.as_deref());
            let opts = update::ApplyOpts {
                version: to.as_deref(),
                manifest: manifest.as_deref(),
                repo: &repo,
                dry_run: *dry_run,
                force: *force,
            };
            let outcome = update::apply(&opts)?;
            Ok(Report { text: outcome.text, data: outcome.data })
        }
    }
}

// ---------------------------------------------------------------- export / import

fn cmd_export(cli: &Cli, out: Option<&std::path::Path>, compact: bool) -> Result<Report> {
    let root = project::resolve_root(cli.project.as_deref())?;
    let conn = db::open_readonly(&project::db_path(&root))?;
    let version = db::migrate::current_version(&conn)?;
    let snapshot = snapshot::export(&conn, version)?;

    let body = if compact {
        serde_json::to_string(&snapshot).unwrap_or_default()
    } else {
        serde_json::to_string_pretty(&snapshot).unwrap_or_default()
    };

    let counts = snapshot.get("counts").cloned().unwrap_or(Value::Null);
    let mut text = format!("schema v{version} · 快照 {} 字节\n", body.len());
    if let Some(map) = counts.as_object() {
        let parts: Vec<String> = map
            .iter()
            .filter(|(_, v)| v.as_u64().unwrap_or(0) > 0)
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        text.push_str(&parts.join(" "));
        text.push('\n');
    }

    match out {
        Some(path) => {
            std::fs::write(path, &body)?;
            text.push_str(&format!("已写入 {}", path.display()));
            Ok(Report { text, data: json!({"file": path.to_string_lossy(), "counts": counts}) })
        }
        None => Ok(Report { text: body, data: snapshot }),
    }
}

fn cmd_import(cli: &Cli, input: &std::path::Path, mode: &str, force: bool) -> Result<Report> {
    if mode != "replace" {
        return Err(AppError::new(
            ErrorCode::Usage,
            format!("--mode 目前只支持 replace，收到 {mode}"),
        ));
    }

    let root = project::resolve_root(cli.project.as_deref())?;
    let config = project::load_config(&root)?;

    let raw = std::fs::read_to_string(input)?;
    let snapshot: Value = serde_json::from_str(&raw).map_err(|e| {
        AppError::new(ErrorCode::SnapshotInvalid, format!("快照不是合法 JSON: {e}"))
    })?;

    let mut conn = db::open_migrated(&project::db_path(&root))?;
    let report = snapshot::import(
        &mut conn,
        &snapshot,
        force,
        (
            &config.project.id,
            &config.project.name,
            &root.to_string_lossy(),
        ),
    )?;

    let rows: Vec<String> = report
        .tables
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(name, n)| format!("{name}={n}"))
        .collect();

    let mut text = format!(
        "已从 {} 导入 · 清掉 {} 行旧数据\n",
        input.display(),
        report.cleared
    );
    text.push_str(&rows.join(" "));
    text.push('\n');
    text.push_str("项目标识已对齐本机配置；异机导入后凭证仍在原机器上，需要 join --rotate 重新签发。");

    Ok(Report {
        text,
        data: json!({
            "cleared": report.cleared,
            "tables": report.tables.iter().map(|(n, c)| json!({"table": n, "rows": c})).collect::<Vec<_>>(),
            "project_aligned": report.project_kept,
        }),
    })
}

// ---------------------------------------------------------------- inbox / next / context

fn cmd_inbox(cli: &Cli) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;
    let mut boxed = views::inbox(&conn, &actor)?;

    let mut text = format!("收件箱 · {}\n", actor.name);
    if let Some(note) = actor.duty_note().filter(|_| actor.is_off_duty()) {
        text.push_str(&format!("（你在下班状态：{note}；接着干就 team on）\n"));
    }
    // 欠账排最前面：这才是「事办完了没」，未读消息只是「消息到了没」
    let debts = debt_block(&conn, &actor, 10, 5);
    if !debts.is_empty() {
        text.push_str(&debts);
        // 欠条段自己不带尾换行，后面跟着的「未读消息」需要一行间隔
        text.push('\n');
    }
    // 询问类消息已经在欠条段挂着，这里不再重复念一遍；
    // 剩下来的是「看到就行」的消息（notification 等），每行带下一步命令
    let unread: Vec<&messages::Message> = boxed
        .pending_messages
        .iter()
        .filter(|m| !messages::needs_reply(&m.msg_type))
        .collect();
    text.push_str(&format!("\n未读消息 {}\n", unread.len()));
    for msg in &unread {
        text.push_str(&format!(
            "  {} · {} · {}   → team msg show {}\n",
            msg.code,
            msg.from_name.clone().unwrap_or_default(),
            msg.subject,
            msg.code
        ));
    }
    if unread.is_empty() {
        text.push_str("  （无）\n");
    }
    // notification 类消息看到摘要就算读过：列出来即置已读，免得未读数只增不减
    let mut acked_codes: Vec<String> = Vec::new();
    for msg in &unread {
        if msg.msg_type == "notification" {
            if let Ok(updated) = messages::ack(&mut conn, &actor, &msg.code) {
                acked_codes.push(updated.code);
            }
        }
    }
    for msg in &mut boxed.pending_messages {
        if acked_codes.iter().any(|code| code == &msg.code) {
            msg.status = "acknowledged".to_string();
        }
    }

    text.push_str(&format!("\n任务 {}\n", boxed.current_tasks.len()));
    for task in &boxed.current_tasks {
        text.push_str(&format!("  {}\n", task_line(task)));
    }
    if boxed.current_tasks.is_empty() {
        text.push_str("  （无）\n");
    }

    if !boxed.participating_tasks.is_empty() {
        text.push_str(&format!("\n参与中（不是我负责） {}\n", boxed.participating_tasks.len()));
        for task in &boxed.participating_tasks {
            text.push_str(&format!("  {}\n", task_line(task)));
        }
    }

    if !boxed.blocked.is_empty() {
        text.push_str("\n阻塞中\n");
        for task in &boxed.blocked {
            text.push_str(&format!(
                "  {} · {}\n",
                task.code,
                task.block_reason.clone().unwrap_or_else(|| "未写明原因".into())
            ));
        }
    }

    text.push_str(&format!("\n新事件 {}\n", boxed.notifications.len()));
    for notice in &boxed.notifications {
        text.push_str(&format!("  {}\n", notice.summary));
    }
    if boxed.notifications.is_empty() {
        text.push_str("  （无）\n");
    }
    // 收件箱里列出来就算送到：标成已投递，下次不再挂着；
    // 只动通知表，不推尾巴游标（尾巴和收件箱各记各的）
    for notice in &boxed.notifications {
        let _ = events::acknowledge_one(&conn, &actor.id, notice.event_id);
    }

    if !boxed.open_pits.is_empty() {
        text.push_str(&format!("\n未填的坑 {}\n", boxed.open_pits.len()));
        for pit in &boxed.open_pits {
            text.push_str(&format!(
                "  {} · {} · {} 字\n",
                pit.code,
                pit.title,
                pit.body_chars()
            ));
        }
    }

    // 模式只在「和观测对不上」时说话：平时不占版面，真踩到人了才提醒一句
    let (effective, locked, detection) = mode::effective(&conn, Some(&actor.id))?;
    if let Some(hint) = mode::mismatch_hint(locked, &detection) {
        text.push_str(&format!("\n\n{hint}"));
    }

    Ok(Report {
        text: text.trim_end().to_string(),
        data: json!({
            "tasks": boxed.current_tasks,
            "participating_tasks": boxed.participating_tasks,
            "messages": boxed.pending_messages,
            "open_threads": boxed.open_threads,
            "blocked": boxed.blocked,
            "notifications": boxed.notifications,
            "recent_events": boxed.recent_events,
            "open_pits": boxed.open_pits,
            "mode": {
                "stored": locked.as_str(),
                "effective": effective.as_str(),
                "review_default": effective.review_default(),
            },
        }),
    })
}

fn cmd_next(cli: &Cli) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;
    let items = views::next_steps(&conn, &actor)?;

    if items.is_empty() {
        return Ok(Report {
            text: "现在没有非做不可的事。想主动找活，team task available。".to_string(),
            data: json!({ "suggestions": [] }),
        });
    }

    let text = items
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {} — {}", i + 1, s.label, s.detail))
        .collect::<Vec<_>>()
        .join("\n");

    Ok(Report { text, data: json!({ "suggestions": items }) })
}

/// 工作模式：项目级、软约束。这里只负责读和写这个开关，行为差异落在默认值上。
fn cmd_mode(cli: &Cli, action: Option<&ModeCmd>) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
    let me = identity.as_ref().map(|actor| actor.id.clone());

    match action {
        Some(ModeCmd::Set { mode, reason }) => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let target = mode::Mode::parse(mode)?;
            // 改成本来就是的值：不写事件。事件表只增不删，一句空转的
            // 「auto → auto」会永久留在审计流里，纯噪音。
            if mode::stored(&conn)? == target {
                let (effective, locked, detection) = mode::effective(&conn, Some(&actor.id))?;
                return Ok(Report {
                    text: format!(
                        "模式已经是 {}，没改\n{}",
                        target.as_str(),
                        mode::describe(effective, locked, &detection)
                    ),
                    data: json!({
                        "previous": target.as_str(),
                        "stored": locked.as_str(),
                        "effective": effective.as_str(),
                        "review_default": effective.review_default(),
                        "evidence": detection.evidence,
                        "changed": false,
                    }),
                });
            }
            let (previous, event_id) = mode::set(&mut conn, actor, target, reason)?;
            let (effective, locked, detection) = mode::effective(&conn, Some(&actor.id))?;
            let text = format!(
                "模式: {} → {}\n{}",
                previous.as_str(),
                locked.as_str(),
                mode::describe(effective, locked, &detection)
            );
            Ok(Report {
                text,
                data: json!({
                    "previous": previous.as_str(),
                    "stored": locked.as_str(),
                    "effective": effective.as_str(),
                    "review_default": effective.review_default(),
                    "evidence": detection.evidence,
                    "event_id": event_id,
                }),
            })
        }
        _ => {
            let (effective, locked, detection) = mode::effective(&conn, me.as_deref())?;
            Ok(Report {
                text: mode::describe(effective, locked, &detection),
                data: json!({
                    "stored": locked.as_str(),
                    "effective": effective.as_str(),
                    "review_default": effective.review_default(),
                    "evidence": detection.evidence,
                    "hint": mode::mismatch_hint(locked, &detection),
                }),
            })
        }
    }
}

/// 当前目标：一句话「这一阶段在做什么」+ 一句话「怎么算完」。
/// 它是编排的锚点——并行链越多，互等的组合越多，一次只推进一个目标，
/// 死锁概率是乘法级下降。
fn cmd_focus(cli: &Cli, action: Option<&FocusCmd>) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;

    match action {
        Some(FocusCmd::Set { text, acceptance }) => {
            let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let focus = steward::set_focus(&mut conn, actor, text, acceptance.as_deref())?;
            Ok(Report {
                text: focus_text(&focus),
                data: json!({ "focus": focus }),
            })
        }
        Some(FocusCmd::Clear) => {
            let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let cleared = steward::clear_focus(&mut conn, actor)?;
            let had_focus = cleared.is_some();
            let text = match &cleared {
                Some(previous) => format!(
                    "已清掉当前目标：{previous}\n\
                     现在没有目标了。没有目标不等于自由，等于每张卡都得各自判断「要不要做」"
                ),
                None => "当前没有目标，不用清".to_string(),
            };
            Ok(Report {
                text,
                data: json!({ "cleared": had_focus, "previous": cleared }),
            })
        }
        _ => {
            let state = steward::state(&conn)?;
            Ok(Report {
                text: match &state.focus {
                    Some(focus) => focus_text(focus),
                    None => "当前目标：未设定\n\
                             没有目标的并行协作迟早互相等：谁都觉得自己在做「当下最重要的事」。\n\
                             定一个：team focus set \"这一阶段在做什么\" --accept \"怎么算完\""
                        .to_string(),
                },
                data: json!({ "focus": state.focus }),
            })
        }
    }
}

fn focus_text(focus: &steward::Focus) -> String {
    let mut text = format!("当前目标：{}", focus.text);
    match &focus.acceptance {
        Some(accept) => text.push_str(&format!("\n验收：{accept}")),
        None => text.push_str("\n验收：（没写。没写验收的目标，做完也说不清算不算完）"),
    }
    if let Some(name) = &focus.set_by_name {
        text.push_str(&format!("\n设定：{name}"));
        if let Some(at) = focus.set_at {
            text.push_str(&format!(" · {}", util::ago(at)));
        }
    }
    text
}

/// 项目主理人：定目标、编排任务、断死锁。不写代码、不审代码。
///
/// 它不是门卫——Agent 之间照旧互派任务，用户照旧直连干活的人。
/// 它只是那个「图上所有人都能看、只有他能改」的人。
fn cmd_steward(cli: &Cli, action: Option<&StewardCmd>) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;

    match action {
        Some(StewardCmd::Take { reason }) => {
            let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let agent = steward::take(&mut conn, actor, reason.as_deref())?;
            Ok(Report {
                text: format!(
                    "{} 接任项目主理人\n\
                     能做的：定当前目标、改派、取消、调优先级、跑 team tick\n\
                     不做的：写代码、验收别人的卡——验收不可逆，编排可逆，两件事不交给同一个人",
                    agents::display_identity(&agent.name, agent.platform.as_deref())
                ),
                data: json!({ "steward": agent }),
            })
        }
        Some(StewardCmd::Transfer { to, reason }) => {
            let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let agent = steward::transfer(&mut conn, actor, to, reason)?;
            Ok(Report {
                text: format!(
                    "主理人已交给 {} · 原因：{reason}（原主理人与接手人都已收到通知）",
                    agents::display_identity(&agent.name, agent.platform.as_deref())
                ),
                data: json!({ "steward": agent }),
            })
        }
        _ => {
            let state = steward::state(&conn)?;
            let mut text = match &state.agent {
                Some(agent) => {
                    let mut line = format!(
                        "主理人：{}",
                        agents::display_identity(&agent.name, agent.platform.as_deref())
                    );
                    if let Some(since) = state.since {
                        line.push_str(&format!("（{}接任）", util::ago(since)));
                    }
                    line
                }
                None => "主理人：未任命\n\
                         human 用 team steward take 指定一个人负责编排；没人时项目照跑，\
                         但互等只能靠人肉发现"
                    .to_string(),
            };
            text.push('\n');
            text.push_str(&match &state.focus {
                Some(focus) => focus_text(focus),
                None => "当前目标：未设定".to_string(),
            });
            Ok(Report {
                text,
                data: json!({ "steward": state.agent, "since": state.since, "focus": state.focus }),
            })
        }
    }
}

/// 一轮调度。只做机械判断，需要人拍板的一律只报告。
fn cmd_tick(cli: &Cli, dry_run: bool) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
    let actor = auth::require_identity(&identity, &ctx.project_id)?;
    let th = deadlock::Threshold::from_config(&ctx.config.deadlock);
    let tick = steward::tick(&mut conn, actor, dry_run, th)?;

    let mut lines: Vec<String> = Vec::new();
    lines.push(if dry_run {
        "tick（演练，不落库）".to_string()
    } else {
        "tick（已落库）".to_string()
    });

    if tick.reclaimed.is_empty() {
        lines.push("僵尸持有者：无".to_string());
    } else {
        lines.push(format!("回收僵尸持有者 {} 张", tick.reclaimed.len()));
        for r in &tick.reclaimed {
            lines.push(format!(
                "  {} {} · {} · 过期 {} · 原状态 {}",
                r.code,
                r.title,
                r.owner.clone().unwrap_or_else(|| "无负责人".into()),
                util::span(r.overdue_secs),
                r.from_status
            ));
        }
    }

    if !tick.unblocked.is_empty() {
        lines.push(format!("依赖已完成，解开阻塞 {} 张", tick.unblocked.len()));
        for u in &tick.unblocked {
            lines.push(format!(
                "  {} {} · 回到 {} 名下",
                u.code,
                u.title,
                u.to_owner.clone().unwrap_or_else(|| "待认领".into())
            ));
        }
    }

    if !tick.stale_blocked.is_empty() {
        lines.push(format!(
            "需要裁决 {} 张（阻塞超 {} 分钟，且没有登记依赖）",
            tick.stale_blocked.len(),
            steward::WAIT_ESCALATE_MINUTES
        ));
        for s in &tick.stale_blocked {
            lines.push(format!(
                "  {} {} · 阻塞 {} · {}",
                s.code,
                s.title,
                util::span(s.blocked_secs),
                s.owner.clone().unwrap_or_else(|| "无负责人".into())
            ));
            if let Some(reason) = &s.reason {
                lines.push(format!("     原因: {reason}"));
            }
        }
        lines.push("  这几个得有人判：改派 / 拆卡 / 降级，别让它一直挂着。".to_string());
    }

    if !tick.mutual_waits.is_empty() {
        lines.push(format!("互等：{}", tick.mutual_waits.join("、")));
        lines.push("  两边都停在对对方的一句话上。谁先回一条，僵局就破了。".to_string());
    }

    if !tick.deadlocks.is_empty() {
        lines.push(format!("⚠ 互锁告警 {} 对（需要主理人裁决）", tick.deadlocks.len()));
        for w in &tick.deadlocks {
            let tag = if w.newly_warned { "【新】" } else { "" };
            lines.push(format!("  {tag}{}", w.text));
        }
        lines.push(format!("  {}", deadlock::ESCALATE_HINT));
    }

    match &tick.focus {
        Some(text) => lines.push(format!("当前目标：{text}")),
        None => lines.push("当前目标：未设定（并行链没有锚点，先定一个）".to_string()),
    }

    if !tick.ready.is_empty() {
        let shown = tick.ready.iter().take(8).cloned().collect::<Vec<_>>().join(" ");
        lines.push(format!("现在就能领 {} 张：{}", tick.ready.len(), shown));
    }

    Ok(Report {
        text: lines.join("\n"),
        data: serde_json::to_value(&tick).unwrap_or(Value::Null),
    })
}

/// 备注：记下来、列出来、定性。三个动作都不改任务状态——
/// 备注是"等定性的一句话"，不是任务。
fn cmd_note(cli: &Cli, cmd: &NoteCmd) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;

    match cmd {
        NoteCmd::Add { task, body } => {
            let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let body = read_body(body.as_deref(), "备注正文")?;
            let note = notes::add(&mut conn, actor, task, &body)?;
            Ok(Report {
                text: format!(
                    "备注 #{} 已记在 {} · {}\n它还等着定性（append / newtask / ignore）——不催人，但别当它不存在",
                    note.short, note.task_code, note.body
                ),
                data: json!({ "note": note }),
            })
        }
        NoteCmd::List { status, task } => {
            let items = notes::list(&conn, status, task.as_deref())?;
            if items.is_empty() {
                let text = if status == "pending" {
                    "没有待定性的备注".to_string()
                } else {
                    format!("没有 {status} 状态的备注")
                };
                return Ok(Report { text, data: json!({ "notes": [] }) });
            }
            let mut lines = vec![format!("{} 条备注", items.len())];
            for n in &items {
                let tag = match (&n.verdict, n.status.as_str()) {
                    (Some(v), "triaged") => format!("[{v}]"),
                    _ => "[待定性]".to_string(),
                };
                lines.push(format!("  {} {tag} {} · {}", n.short, n.task_code, n.body));
                lines.push(format!(
                    "      {}{}",
                    n.author_name.clone().unwrap_or_else(|| "-".into()),
                    n.verdict_note
                        .clone()
                        .filter(|v| !v.is_empty())
                        .map(|v| format!(" · 结论：{v}"))
                        .unwrap_or_default()
                ));
            }
            Ok(Report {
                text: lines.join("\n"),
                data: json!({ "notes": items }),
            })
        }
        NoteCmd::Triage { note, verdict, note_text } => {
            let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let n = notes::triage(
                &mut conn,
                actor,
                note,
                verdict,
                note_text.as_deref().unwrap_or(""),
            )?;
            let next = match verdict.as_str() {
                "append" => format!(
                    "下一步：team task append {} --what \"...\"，把这句话翻译成这一轮的要求",
                    n.task_code
                ),
                "newtask" => "下一步：team task create \"...\" 另开一张".to_string(),
                _ => "不用动，它只是被记下来了".to_string(),
            };
            Ok(Report {
                text: format!("备注 #{} 定性为 {verdict}\n{next}", n.short),
                data: json!({ "note": n }),
            })
        }
    }
}

/// 一屏简报：进来先看这一屏，比翻十个命令快。
/// 只读，不拦截任何人——它是「现在项目什么样」，不是「你该干什么」。
fn cmd_board(cli: &Cli) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let now = now_ts();
    let state = steward::state(&conn)?;

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("项目 {}", ctx.project_name));
    lines.push(match &state.agent {
        Some(agent) => format!(
            "主理人 {}（team steward 看详情）",
            agents::display_identity(&agent.name, agent.platform.as_deref())
        ),
        None => "主理人：未任命（human 用 team steward take 指定）".to_string(),
    });
    lines.push(match &state.focus {
        Some(focus) => match &focus.acceptance {
            Some(accept) => format!("当前目标：{} · 验收：{accept}", focus.text),
            None => format!("当前目标：{} · 验收未写", focus.text),
        },
        None => "当前目标：未设定（没有目标时，「什么该做」只能各自猜）".to_string(),
    });

    // 计数
    let count = |sql: &str| -> Result<i64> { Ok(conn.query_row(sql, [], |r| r.get(0))?) };
    let active = count(
        "SELECT COUNT(*) FROM tasks WHERE status IN ('claimed', 'in_progress')",
    )?;
    let blocked = count("SELECT COUNT(*) FROM tasks WHERE status = 'blocked'")?;
    let review = count("SELECT COUNT(*) FROM tasks WHERE status IN ('submitted', 'reviewing')")?;
    let ready = count(
        "SELECT COUNT(*) FROM tasks t WHERE t.status = 'available'
           AND NOT EXISTS (
             SELECT 1 FROM task_dependencies d JOIN tasks up ON up.id = d.depends_on
              WHERE d.task_id = t.id AND d.dependency_type = 'hard'
                AND up.status NOT IN ('completed', 'cancelled'))",
    )?;
    lines.push(format!("进行中 {active} · 可领 {ready} · 阻塞 {blocked} · 待验收 {review}"));

    // 异常：这三类都是「没人喊，但确实卡住了」
    let mut stmt = conn.prepare(
        "SELECT t.code, t.title, (SELECT name FROM agents WHERE agents.id = t.assignee),
                t.lease_expires_at
           FROM tasks t
          WHERE t.lease_expires_at IS NOT NULL AND t.lease_expires_at <= ?1
            AND t.status IN ('claimed', 'in_progress')
          ORDER BY t.lease_expires_at LIMIT 5",
    )?;
    let stale_leases = stmt
        .query_map(rusqlite::params![now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut stmt = conn.prepare(
        "SELECT t.code, t.title, (SELECT name FROM agents WHERE agents.id = t.assignee)
           FROM tasks t
          WHERE t.status = 'blocked' AND t.updated_at <= ?1
          ORDER BY t.updated_at LIMIT 5",
    )?;
    let long_blocked = stmt
        .query_map(rusqlite::params![now - steward::WAIT_ESCALATE_MINUTES * 60], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let threads = views::open_threads_all(&conn)?;
    let waits = views::mutual_waits_all(&threads);
    let deadlocks =
        deadlock::active_warnings(&conn, deadlock::Threshold::from_config(&ctx.config.deadlock), now)?;

    if stale_leases.is_empty() && long_blocked.is_empty() && waits.is_empty() && deadlocks.is_empty() {
        lines.push("异常：无".to_string());
    } else {
        lines.push("异常:".to_string());
        for (code, title, owner, expires) in &stale_leases {
            lines.push(format!(
                "  · 租约过期 {code} {title}（{}，过期 {}）——跑 team tick 回收",
                owner.clone().unwrap_or_else(|| "无负责人".into()),
                util::span(now - expires)
            ));
        }
        for (code, title, owner) in &long_blocked {
            lines.push(format!(
                "  · 长时间阻塞 {code} {title}（{}）——改派 / 拆卡 / 降级，得有人判",
                owner.clone().unwrap_or_else(|| "无负责人".into())
            ));
        }
        for (a, b) in &waits {
            lines.push(format!("  · 互等 {a} ↔ {b}：两边都在等对方回话，谁都不动"));
        }
        if !deadlocks.is_empty() {
            for w in &deadlocks {
                lines.push(format!("  {} ——找主理人裁决，别互相等", w.text));
            }
        }
    }

    // 待定性备注
    let pending = notes::list(&conn, "pending", None)?;
    if pending.is_empty() {
        lines.push("待定性备注：无".to_string());
    } else {
        lines.push(format!("待定性备注 {} 条:", pending.len()));
        for n in pending.iter().take(5) {
            lines.push(format!(
                "  · #{} {} {}（{}）",
                n.short,
                n.task_code,
                n.body,
                n.author_name.clone().unwrap_or_else(|| "-".into())
            ));
        }
        if pending.len() > 5 {
            lines.push(format!("  还有 {} 条，team note list 看全", pending.len() - 5));
        }
    }

    lines.push(
        "规约：改需求用 team task append；临时要求用 team task note 记一句；\
         卡住了先 team tick 看一眼，别干等"
            .to_string(),
    );

    Ok(Report {
        text: lines.join("\n"),
        data: json!({
            "steward": state.agent,
            "focus": state.focus,
            "counts": {
                "active": active,
                "ready": ready,
                "blocked": blocked,
                "reviewing": review,
            },
            "stale_leases": stale_leases.iter().map(|(code, title, owner, expires)| json!({
                "code": code, "title": title, "owner": owner, "overdue_secs": now - expires
            })).collect::<Vec<_>>(),
            "long_blocked": long_blocked.iter().map(|(code, title, owner)| json!({
                "code": code, "title": title, "owner": owner
            })).collect::<Vec<_>>(),
            "mutual_waits": waits.iter().map(|(a, b)| json!({"a": a, "b": b})).collect::<Vec<_>>(),
            "deadlock_warnings": deadlocks,
            "notes_pending": pending,
        }),
    })
}

/// 下班：把「别给我派活」这件事落到库里，而不是留在聊天记录里。
fn cmd_off(cli: &Cli, reason: Option<&str>) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;
    let reason = reason.unwrap_or("").trim().to_string();

    match agents::set_off(&conn, &actor, &reason)? {
        None => Ok(Report {
            text: format!(
                "{} 已经在岗外了（{}）。要回来就 team on\n",
                actor.name,
                actor.duty_note().unwrap_or_else(|| "已下班".to_string())
            ),
            data: json!({ "agent": actor.name, "off_duty": true, "changed": false }),
        }),
        Some((event_id, since)) => {
            let mut text = format!("{} 下班了", actor.name);
            if !reason.is_empty() {
                text.push_str(&format!("，原因：{reason}"));
            }
            text.push('\n');
            text.push_str("别人不会再给你派活；手上没交的卡还在你名下，走之前该交的交、该留交接的留。\n");
            text.push_str("回来时 team on。");
            Ok(Report {
                text,
                data: json!({
                    "agent": actor.name,
                    "off_duty": true,
                    "since": since,
                    "reason": if reason.is_empty() { json!(null) } else { json!(reason) },
                    "event_id": event_id,
                }),
            })
        }
    }
}

/// 上班：只清标记，不动任务与消息——那些是事实，不该被状态变化抹掉。
fn cmd_on(cli: &Cli) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;

    match agents::set_on(&conn, &actor)? {
        None => Ok(Report {
            text: format!("{} 本来就在岗\n", actor.name),
            data: json!({ "agent": actor.name, "off_duty": false, "changed": false }),
        }),
        Some(event_id) => {
            let held = conn.query_row(
                "SELECT COUNT(*) FROM tasks WHERE assignee = ?1 AND status IN ('claimed','in_progress')",
                rusqlite::params![actor.id],
                |r| r.get::<_, i64>(0),
            )?;
            let mut text = format!("{} 回来了，可以接活。", actor.name);
            if held > 0 {
                text.push_str(&format!("你名下还有 {held} 张没交的卡，先接着干。"));
            }
            Ok(Report {
                text,
                data: json!({ "agent": actor.name, "off_duty": false, "event_id": event_id, "open_tasks": held }),
            })
        }
    }
}

fn cmd_context(cli: &Cli, task: Option<&str>, budget: Option<usize>) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;
    let (text, budget_report) = views::context(&conn, &ctx.root, &actor, task, budget)?;
    let mut out = text.clone();
    if let Some(limit) = budget_report.limit {
        out.push_str(&format!(
            "\n> budget: {}/{} · truncated: {}\n",
            budget_report.used, limit, budget_report.truncated
        ));
    }

    Ok(Report { text: out.trim_end().to_string(), data: json!({ "context": text, "budget": budget_report }) })
}

// ---------------------------------------------------------------- decisions

fn decision_line(d: &decisions::Decision) -> String {
    format!(
        "{:<9} {:<11} v{:<3} {:<8} {}",
        d.code.clone().unwrap_or_default(),
        d.status,
        d.version,
        d.scope,
        d.title
    )
}

fn cmd_decision(cli: &Cli, cmd: &DecisionCmd) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    // 看决策不需要身份，提/定/否才需要
    let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;

    match cmd {
        DecisionCmd::Propose { title, scope, body, supersedes } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let d = decisions::propose(
                &mut conn,
                actor,
                title,
                scope,
                body,
                supersedes.as_deref(),
            )?;
            Ok(Report {
                text: format!("已提出\n{}", decision_line(&d)),
                data: json!({ "decision": d }),
            })
        }
        DecisionCmd::Accept { decision } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let d = decisions::accept(&mut conn, actor, decision)?;
            Ok(Report {
                text: format!("已定案\n{}", decision_line(&d)),
                data: json!({ "decision": d }),
            })
        }
        DecisionCmd::Reject { decision } => {
            let actor = auth::require_identity(&identity, &ctx.project_id)?;
            let d = decisions::reject(&mut conn, actor, decision)?;
            Ok(Report {
                text: format!("已否决\n{}", decision_line(&d)),
                data: json!({ "decision": d }),
            })
        }
        DecisionCmd::List { status, scope } => {
            let items = decisions::list(&conn, status.as_deref(), scope.as_deref())?;
            if items.is_empty() {
                return Ok(Report { text: "（没有决策）".into(), data: json!({ "decisions": [] }) });
            }
            let text = items.iter().map(decision_line).collect::<Vec<_>>().join("\n");
            Ok(Report { text, data: json!({ "decisions": items }) })
        }
        DecisionCmd::Export { status } => {
            let items = decisions::list(&conn, status.as_deref(), None)?;
            let text = decisions::to_markdown(&items);
            Ok(Report { text, data: json!({ "decisions": items }) })
        }
    }
}

// ---------------------------------------------------------------- messages

fn read_body(body: Option<&str>, what: &str) -> Result<String> {
    match body {
        Some(text) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        Some(_) => Err(AppError::new(ErrorCode::Usage, format!("{what}不能为空"))),
        None => {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            if buf.trim().is_empty() {
                return Err(AppError::new(
                    ErrorCode::Usage,
                    format!("{what}为空：用 --body \"...\" 或通过 stdin 传入"),
                ));
            }
            Ok(buf.trim().to_string())
        }
    }
}

/// 结论翻成人话；没有结论就是空串，别在行尾留个空括号
fn verdict_word(verdict: Option<&str>) -> &'static str {
    match verdict {
        Some("approved") => "  ⟨通过⟩",
        Some("changes_requested") => "  ⟨要改⟩",
        Some("comment") => "  ⟨评论⟩",
        Some(_) => "  ⟨结论?⟩",
        None => "",
    }
}

fn message_line(msg: &messages::Message) -> String {
    let from = msg.from_name.clone().unwrap_or_else(|| msg.from_agent.clone());
    let to = msg.to_name.clone().unwrap_or_else(|| msg.to_agent.clone());
    let task = msg.task_code.clone().unwrap_or_else(|| "-".to_string());
    // 未闭环要看得见：这是「谁还欠着谁」的唯一提示
    let open = if msg.closed_at.is_some() {
        ""
    } else if msg.replied_at.is_none() {
        " ·未闭环"
    } else {
        ""
    };
    format!(
        "{:<8} {:<12} {} → {:<14} [{:<6}] {:<10} {}{}{}",
        msg.code,
        msg.msg_type,
        from,
        to,
        msg.status,
        task,
        msg.subject,
        verdict_word(msg.verdict.as_deref()),
        open
    )
}

fn message_report(lead: String, msg: &messages::Message) -> Report {
    let mut text = format!("{lead}\n{}", message_line(msg));
    if let Some(expects) = &msg.expects {
        text.push_str(&format!("\n  他要：{expects}"));
    }
    if !msg.body.is_empty() {
        text.push_str(&format!("\n  {}", msg.body.replace('\n', "\n  ")));
    }
    if let Some(reason) = &msg.decline_reason {
        text.push_str(&format!("\n  拒绝理由：{reason}"));
    }
    Report { text, data: json!({ "message": msg }) }
}

fn cmd_msg(cli: &Cli, cmd: &MsgCmd) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let mut conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;

    match cmd {
        MsgCmd::Send { to, msg_type, task, subject, body, verdict, expects } => {
            let body = read_body(body.as_deref(), "消息正文")?;
            let outcome = messages::send(
                &mut conn,
                &actor,
                to,
                msg_type,
                task.as_deref(),
                subject,
                &body,
                verdict.as_deref(),
                expects.as_deref(),
            )?;
            let msg = outcome.message;
            let mut report = message_report(format!("已发送 {}", msg.code), &msg);
            if let Some(note) = outcome.note {
                report.text.push_str(&format!("\n{note}"));
            }
            if msg.expects.is_none() && expects.is_none() && matches!(
                msg.msg_type.as_str(),
                "request" | "question" | "blocker" | "review"
            ) {
                report.text.push_str(
                    "\n提示：加 --expects \"我要他回什么\" 能让对方一次答到点上，少一轮来回",
                );
            }
            Ok(report)
        }
        MsgCmd::List { unread, task } => {
            let items = messages::list(&conn, &actor, *unread, task.as_deref())?;
            if items.is_empty() {
                let hint = if *unread { "（没有未读消息）" } else { "（没有消息）" };
                return Ok(Report { text: hint.to_string(), data: json!({ "messages": [] }) });
            }
            let text = items.iter().map(message_line).collect::<Vec<_>>().join("\n");
            Ok(Report { text, data: json!({ "messages": items }) })
        }
        MsgCmd::Show { msg } => {
            let mut m = messages::get(&conn, msg)?;
            // 私信只在会话双方之间展开；挂在任务下的消息是任务讨论，任务相关人也能看
            let in_conversation = m.from_agent == actor.id || m.to_agent == actor.id;
            let in_task_chat = messages::can_view_task_chat(&conn, &actor, &m)?;
            if !in_conversation && !in_task_chat {
                return Err(AppError::new(
                    ErrorCode::PermissionDenied,
                    format!("{} 不在 {} 的会话里，看不到正文", actor.name, m.code),
                ));
            }
            // 读即已读：收件人展开正文就自动置 acknowledged，不用再回来补一条 msg ack
            if m.to_agent == actor.id && m.status == "pending" {
                m = messages::ack(&mut conn, &actor, &m.code)?;
            }
            let status = match m.status.as_str() {
                "pending" => "未读",
                "acknowledged" => "已读",
                "resolved" => "已解决",
                "closed" => "已关闭",
                other => other,
            }
            .to_string();
            let replied = m
                .replied_at
                .map(util::ago)
                .unwrap_or_else(|| "未回复".to_string());
            let mut text = message_line(&m);
            text.push_str("\n");
            if m.body.is_empty() {
                text.push_str("\n（无正文）");
            } else {
                text.push_str(&format!("\n{}", m.body));
            }
            text.push_str(&format!(
                "\n\n状态 {status} · 发出 {} · 回复 {replied}",
                util::ago(m.created_at)
            ));
            if let Some(verdict) = &m.verdict {
                text.push_str(&format!("\n结论 {verdict}"));
            }
            Ok(Report { text, data: json!({ "message": m }) })
        }
        MsgCmd::Reply { msg, body, verdict } => {
            let body = read_body(body.as_deref(), "消息正文")?;
            let reply = messages::reply(&mut conn, &actor, msg, &body, verdict.as_deref())?;
            Ok(message_report(format!("已回复 {}", msg), &reply))
        }
        MsgCmd::Ack { msg } => {
            let updated = messages::ack(&mut conn, &actor, msg)?;
            Ok(message_report(format!("已确认收到 {}", updated.code), &updated))
        }
        MsgCmd::Decline { msg, reason } => {
            let updated = messages::decline(&mut conn, &actor, msg, reason)?;
            Ok(message_report(format!("已拒绝 {}", updated.code), &updated))
        }
        MsgCmd::Close { msg } => {
            let updated = messages::close(&mut conn, &actor, msg)?;
            Ok(message_report(format!("已结案 {}", updated.code), &updated))
        }
        MsgCmd::Resolve { msg } => {
            let updated = messages::resolve(&mut conn, &actor, msg)?;
            Ok(message_report(format!("已标记解决 {}", updated.code), &updated))
        }
    }
}

// ---------------------------------------------------------------- events / wait

fn parse_duration(raw: &str) -> Result<std::time::Duration> {
    let trimmed = raw.trim();
    let (value, unit) = match trimmed.find(|c: char| !c.is_ascii_digit() && c != '.') {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, "s"),
    };
    let number: f64 = value
        .parse()
        .map_err(|_| AppError::new(ErrorCode::Usage, format!("无法解析时长: {raw}")))?;
    let secs = match unit {
        "" | "s" => number,
        "ms" => number / 1000.0,
        "m" => number * 60.0,
        "h" => number * 3600.0,
        _ => return Err(AppError::new(ErrorCode::Usage, format!("不支持的时长单位: {unit}"))),
    };
    Ok(std::time::Duration::from_secs_f64(secs.max(0.0)))
}

fn cmd_event(cli: &Cli, cmd: &EventCmd) -> Result<Report> {
    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    // 事件流是公开档案：有身份就顺带给游标，没有也能读。
    // 这里给的是「不过滤」那条游标，`wait` 按过滤条件各记各的，别拿错了。
    let identity = auth::authenticate_optional(&conn, &ctx.project_id, cli.agent.as_deref())?;
    let cursor = match &identity {
        Some(actor) => wait::read_cursor(&conn, &actor.id, "")?,
        None => 0,
    };

    match cmd {
        EventCmd::List { since, event_type, limit } => {
            let items = wait::list(&conn, Some(*since), event_type.as_deref(), *limit)?;
            if items.is_empty() {
                return Ok(Report {
                    text: format!("（#{since} 之后没有事件）"),
                    data: json!({"events": [], "cursor": cursor}),
                });
            }
            let text = items
                .iter()
                .map(|event| wait::describe(&conn, event))
                .collect::<Vec<_>>()
                .join("\n");
            let tail = match &identity {
                Some(_) => format!("\n\n我的游标: #{cursor}"),
                None => "\n\n（未带身份，不给游标）".to_string(),
            };
            Ok(Report {
                text: format!("{text}{tail}"),
                data: json!({"events": items, "cursor": cursor}),
            })
        }
    }
}

fn cmd_wait(
    cli: &Cli,
    timeout: &str,
    interval: &str,
    from: Option<&str>,
    task: Option<&str>,
    event_type: Option<&str>,
    from_cursor: Option<i64>,
    follow: bool,
) -> Result<Report> {
    if follow && cli.format == Format::Json {
        return Err(AppError::new(
            ErrorCode::Usage,
            "--follow 是一条一条往外打，只支持文本输出；要 JSON 就一次等一条",
        ));
    }

    let ctx = project_ctx(cli)?;
    let conn = open_db(&ctx)?;
    let actor = authenticate(&conn, &ctx, cli)?;

    let timeout = parse_duration(timeout)?;
    let interval = parse_duration(interval)?;

    // --from 以前直接把名字塞进 SQL 跟 from_agent(UUID) 比，永远匹配不上。
    // 名字、UUID 都收，先翻译成 id 再查。
    let from_id = match from {
        Some(raw) => Some(match agents::find_by_name(&conn, raw)? {
            Some(agent) => agent.id,
            None => {
                let by_id: Option<String> = conn
                    .query_row("SELECT id FROM agents WHERE id = ?1", [raw], |r| r.get(0))
                    .ok();
                by_id.ok_or_else(|| {
                    AppError::new(ErrorCode::AgentNotFound, format!("Agent {raw} 不存在"))
                })?
            }
        }),
        None => None,
    };

    let filter = wait::Filter {
        from: from_id,
        task_id: match task {
            Some(reference) => Some(tasks::get(&conn, reference)?.id),
            None => None,
        },
        event_type: event_type.map(|s| s.to_string()),
    };

    let cursor = match from_cursor {
        Some(value) => value,
        None => wait::read_cursor(&conn, &actor.id, &filter.key())?,
    };
    drop(conn);

    let db_path = project::db_path(&ctx.root);

    // 跟随模式：来一条打一条，直到 Ctrl-C。超时不算失败，只是这一轮没人说话。
    if follow {
        let mut cursor = cursor;
        let mut count = 0usize;
        loop {
            match wait::wait(&db_path, &actor.id, cursor, &filter, timeout, interval) {
                Ok(outcome) => {
                    let conn = db::open_readonly(&db_path)?;
                    println!("{}", wait::describe(&conn, &outcome.event));
                    count += 1;
                    cursor = outcome.cursor;
                }
                Err(err) if err.code == ErrorCode::Timeout => continue,
                Err(err) if err.code == ErrorCode::Interrupted => break,
                Err(err) => return Err(err),
            }
        }
        return Ok(Report {
            text: format!("已停止跟随，共输出 {count} 条事件"),
            data: json!({"events": count, "cursor": cursor}),
        });
    }

    let outcome = wait::wait(&db_path, &actor.id, cursor, &filter, timeout, interval)?;

    let conn = db::open_readonly(&db_path)?;
    // 过滤条件的游标是独立的：不说明白，Agent 会以为「换个 --task 怎么又收到旧事件」
    let scope = if outcome.filter_key.is_empty() {
        String::new()
    } else {
        format!("（游标键 {}，与不过滤的游标分开记）", outcome.filter_key)
    };
    let text = format!(
        "{}\n游标推进{}: {} → {}",
        wait::describe(&conn, &outcome.event),
        scope,
        cursor,
        outcome.cursor
    );
    Ok(Report {
        text,
        data: json!({
            "event": outcome.event,
            "previous_cursor": cursor,
            "cursor": outcome.cursor,
            "filter_key": outcome.filter_key,
        }),
    })
}


