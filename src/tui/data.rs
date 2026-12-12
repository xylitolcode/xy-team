//! 只读快照：把「人想看的东西」一次读全。
//!
//! 每一条查询都满足三条约束：不写库、不需要身份、不碰游标和通知。
//! 缺表（旧库）不该让整个界面崩掉——`load` 里每一块都单独兜底，
//! 读不到就留空并记一条 warning，界面照常画。

use crate::agents::{self, Agent};
use crate::db;
use crate::decisions::{self, Decision};
use crate::deps::{self, Dependency};
use crate::messages::{self, Message};
use crate::milestones::{self, Milestone};
use crate::mode::{self, Mode};
use crate::pits::{self, Pit};
use crate::tasks::{self, Task};
use crate::util::{ago, now_ts};
use crate::views::{self, GlobalThread};
use crate::wait::{self, Event};
use std::path::Path;

/// 事件流一次取多少条。够翻一阵，又不至于每 100ms 全量重查
const EVENT_LIMIT: i64 = 300;
/// 消息页取多少条
const MESSAGE_LIMIT: i64 = 200;

/// 「需要你」的程度。数字越小越急，排序用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// 死锁、阻塞：没人推就永远不动
    Stuck,
    /// 待审核、待定决策：等一个人点头
    Waiting,
    /// 只是提个醒
    Info,
}

#[derive(Debug, Clone)]
pub struct Attention {
    pub level: Level,
    /// 一眼能认出的标签，如「互等」「待审核」
    pub tag: &'static str,
    pub text: String,
    /// 为什么这件事需要人，以及大概怎么处理
    pub why: String,
    /// 关联的任务 / 消息编号，界面可以拿去跳转
    pub ref_code: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ModeView {
    pub locked: Mode,
    pub effective: Mode,
    pub evidence: Vec<String>,
    pub mismatch: Option<String>,
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub project_name: String,
    pub schema: u32,
    pub schema_latest: u32,
    /// 读这一帧的时刻
    pub at: i64,
    /// 某块没读出来时的说明，顶部显示
    pub warnings: Vec<String>,

    pub tasks: Vec<Task>,
    pub agents: Vec<Agent>,
    pub messages: Vec<Message>,
    pub threads: Vec<GlobalThread>,
    /// (A, B) 互等对
    pub deadlocks: Vec<(String, String)>,
    pub decisions: Vec<Decision>,
    pub milestones: Vec<Milestone>,
    pub pits: Vec<Pit>,
    /// 按任务编号索引的依赖
    pub deps: std::collections::HashMap<String, Vec<Dependency>>,
    pub mode: Option<ModeView>,
    /// 事件流，最新在前
    pub events: Vec<Event>,
    /// 对应 `events` 的人话描述，渲染时直接用
    pub event_lines: Vec<String>,

    pub attention: Vec<Attention>,
}

impl Snapshot {
    pub fn count(&self, status: &str) -> usize {
        self.tasks.iter().filter(|t| t.status == status).count()
    }

    /// 完成度分母：取消的不算，否则一取消进度就倒退
    pub fn progress(&self) -> (usize, usize) {
        let total = self.tasks.iter().filter(|t| t.status != "cancelled").count();
        (self.count("completed"), total)
    }
}

pub fn load(db_path: &Path, project_name: &str) -> crate::error::Result<Snapshot> {
    // 只读连接：不迁移、不建表。这是 TUI 的第一条硬规矩
    let conn = db::open_readonly(db_path)?;
    let schema = db::migrate::current_version(&conn)?;
    let schema_latest = db::migrate::latest_version();

    let mut warnings = Vec::new();
    if schema < schema_latest {
        warnings.push(format!(
            "库是 schema v{schema}，本程序按 v{schema_latest} 读。TUI 不迁移（只读），跑任意一条读命令即可升级"
        ));
    }

    let tasks = read(&mut warnings, "任务", || tasks::list(&conn, None, None, None))?;
    let agents = read(&mut warnings, "队友", || agents::list(&conn))?;
    let decisions = read(&mut warnings, "决策", || decisions::list(&conn, None, None))?;
    let milestones = read(&mut warnings, "里程碑", || milestones::list(&conn, None))?;
    let pits = read(&mut warnings, "坑板", || pits::list(&conn, None, None))?;
    let messages = read(&mut warnings, "消息", || messages::list_all(&conn, MESSAGE_LIMIT))?;
    let threads = read(&mut warnings, "会话", || views::open_threads_all(&conn))?;
    let events = read(&mut warnings, "事件", || wait::recent(&conn, EVENT_LIMIT))?;
    let mode = read_opt(&mut warnings, "模式", || mode::effective(&conn, None));

    let event_lines = events
        .iter()
        .map(|e| wait::describe(&conn, e))
        .collect::<Vec<_>>();

    let mut deps: std::collections::HashMap<String, Vec<Dependency>> = std::collections::HashMap::new();
    for task in &tasks {
        if let Ok(list) = deps::of_task(&conn, &task.id) {
            if !list.is_empty() {
                deps.insert(task.code.clone(), list);
            }
        }
    }

    let deadlocks = views::mutual_waits_all(&threads);

    let mut snap = Snapshot {
        project_name: project_name.to_string(),
        schema,
        schema_latest,
        at: now_ts(),
        warnings,
        tasks,
        agents,
        messages,
        threads,
        deadlocks,
        decisions,
        milestones,
        pits,
        deps,
        mode: mode.map(|(effective, locked, detection)| ModeView {
            locked,
            effective,
            evidence: detection.evidence.clone(),
            mismatch: mode::mismatch_hint(locked, &detection),
        }),
        events,
        event_lines,
        attention: Vec::new(),
    };
    snap.attention = build_attention(&snap);
    Ok(snap)
}

/// 读一块数据。失败不中断，记一条 warning 让界面自己说
fn read<T>(
    warnings: &mut Vec<String>,
    what: &str,
    f: impl FnOnce() -> crate::error::Result<T>,
) -> crate::error::Result<T>
where
    T: Default,
{
    match f() {
        Ok(value) => Ok(value),
        Err(err) => {
            warnings.push(format!("{what}读不出来：{}", err.message));
            Ok(T::default())
        }
    }
}

/// 同 `read`，但读不到就是「没有」。模式、选中项这类东西没有合理的默认值，
/// 硬给一个会把「读失败了」显示成「模式是 solo」。
fn read_opt<T>(
    warnings: &mut Vec<String>,
    what: &str,
    f: impl FnOnce() -> crate::error::Result<T>,
) -> Option<T> {
    match f() {
        Ok(value) => Some(value),
        Err(err) => {
            warnings.push(format!("{what}读不出来：{}", err.message));
            None
        }
    }
}

/// 汇总「需要人介入」的事，按紧急程度排。
///
/// 视角和 Agent 收件箱正好相反：Agent 关心「我欠谁」，人关心
/// 「谁卡住了、要我拍什么板」。所以这里只挑人推得动的东西。
fn build_attention(snap: &Snapshot) -> Vec<Attention> {
    let mut out: Vec<Attention> = Vec::new();
    let now = snap.at;

    for (a, b) in &snap.deadlocks {
        out.push(Attention {
            level: Level::Stuck,
            tag: "互等",
            text: format!("{a} 和 {b} 互相在等对方"),
            why: "两边都挂着，谁也不会先动。只有人能拍板：替其中一方做掉，或把这条线结掉".into(),
            ref_code: None,
        });
    }

    for task in &snap.tasks {
        match task.status.as_str() {
            "blocked" => out.push(Attention {
                level: Level::Stuck,
                tag: "阻塞",
                text: format!("{} {}", task.code, task.title),
                why: format!(
                    "负责人 {} 说卡在：{}",
                    task.assignee_display(),
                    task.block_reason.as_deref().unwrap_or("（没写原因）")
                ),
                ref_code: Some(task.code.clone()),
            }),
            "submitted" | "reviewing" => out.push(Attention {
                level: Level::Waiting,
                tag: "待审核",
                text: format!("{} {}", task.code, task.title),
                why: format!(
                    "{} 提交了，审核方式是{}，等一个人验收",
                    task.assignee_display(),
                    match task.review_mode.as_str() {
                        "self" => "自己验",
                        "auto" => "提交即完成",
                        _ => "他人验收",
                    }
                ),
                ref_code: Some(task.code.clone()),
            }),
            _ => {}
        }
    }

    // 下了班（或离线）但手上还有没交的卡：接手的人得先看交接
    for agent in &snap.agents {
        if !matches!(agent.status_label(now), "off" | "offline") {
            continue;
        }
        let open: Vec<&Task> = snap
            .tasks
            .iter()
            .filter(|t| t.assignee.as_deref() == Some(agent.id.as_str()))
            .filter(|t| matches!(t.status.as_str(), "claimed" | "in_progress" | "blocked"))
            .collect();
        if open.is_empty() {
            continue;
        }
        let codes: Vec<&str> = open.iter().map(|t| t.code.as_str()).collect();
        out.push(Attention {
            level: Level::Waiting,
            tag: "卡没交",
            text: format!("{} 手上还有 {} 张卡没交", agent.name, open.len()),
            why: format!(
                "{}：{}。接手前先看交接，别当项目是空的",
                agent.duty_note().unwrap_or_else(|| "已离线".into()),
                codes.join("、")
            ),
            ref_code: None,
        });
    }

    for decision in snap.decisions.iter().filter(|d| d.status == "proposed") {
        out.push(Attention {
            level: Level::Waiting,
            tag: "待定决策",
            text: format!(
                "{} {}",
                decision.code.clone().unwrap_or_default(),
                decision.title
            ),
            why: "提案还没定案，Agent 之间无法据此统一口径".into(),
            ref_code: decision.code.clone(),
        });
    }

    let open_pits = snap.pits.iter().filter(|p| p.status == "open").count();
    if open_pits > 0 {
        out.push(Attention {
            level: Level::Info,
            tag: "未填的坑",
            text: format!("{open_pits} 个坑还没填"),
            why: "踩过的坑没填，下一个来的 Agent 会再踩一遍".into(),
            ref_code: None,
        });
    }

    let stale: Vec<&GlobalThread> = snap
        .threads
        .iter()
        .filter(|t| now - t.created_at > 3600)
        .collect();
    if !stale.is_empty() {
        out.push(Attention {
            level: Level::Info,
            tag: "久等的会话",
            text: format!("{} 条会话挂着超过一小时", stale.len()),
            why: format!(
                "最久的一条：{} → {}「{}」· {}",
                stale[0].from_name,
                stale[0].to_name,
                stale[0].subject,
                ago(stale[0].created_at)
            ),
            ref_code: Some(stale[0].anchor_code.clone()),
        });
    }

    out.sort_by_key(|a| a.level);
    out
}
