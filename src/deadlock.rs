//! 互锁（死锁）信号：**只检测、只升级告警，不自动解**。
//!
//! 为什么只报不自动解：工具替人猜，容易把「有人在认真等一个答案」误判成死锁。
//! 工具能把「你们在互相等」变成一条能被看见的事实，并且强制把话术引到
//! 「找主理人裁决」上——禁止「让对方先完成、自己再来」这种推脱。
//!
//! 三类信号（都按阈值升级：同一对在窗口内重复出现 `warn_repeats` 次，
//! 或首次出现后持续 `warn_after_secs` 仍未解）：
//!
//! - `cycle`：依赖成环尝试。登记当场就被拒（环不落库），但每次尝试都记下来；
//! - `mutual_wait`：消息层互等。A 停在对 B 的问题上，B 也停在对 A 的问题上；
//! - `blocked_pair`：双向阻塞。任务 X 的 block_reason 引用了 Y 的编号，
//!   Y 的 block_reason 又引用了 X，而两者并没有登记依赖。

use crate::agents::Agent;
use crate::config::Deadlock;
use crate::error::Result;
use crate::events;
use crate::tasks::Task;
use crate::util;
use crate::views;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;

pub const KIND_CYCLE: &str = "cycle";
pub const KIND_MUTUAL_WAIT: &str = "mutual_wait";
pub const KIND_BLOCKED_PAIR: &str = "blocked_pair";

/// 固定话术：不推脱、不互等，交给主理人裁决；裁决不了由主理人向用户汇报。
pub const ESCALATE_HINT: &str = "禁止「让对方先完成、自己再来」的推脱话术；正确动作：\
先给主理人发消息（team msg send --to 主理人 --type question --body \"...\" --expects \"要个裁决\"），\
由主理人裁决（改派 / 拆卡 / 调序）；主理人裁决不了，向用户汇报。";

/// 互锁信号升级为告警的阈值
#[derive(Debug, Clone, Copy)]
pub struct Threshold {
    pub warn_after_secs: i64,
    pub warn_repeats: i64,
}

impl Default for Threshold {
    fn default() -> Self {
        Self { warn_after_secs: 10 * 60, warn_repeats: 2 }
    }
}

impl Threshold {
    pub fn from_config(cfg: &Deadlock) -> Self {
        Self { warn_after_secs: cfg.warn_after_minutes * 60, warn_repeats: cfg.warn_repeats }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Watch {
    pub pair_key: String,
    pub kind: String,
    pub parties: Vec<String>,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    pub hits: i64,
    pub warned_at: Option<i64>,
}

/// 给 tick / board 展示的一条互锁告警
#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    pub kind: String,
    pub parties: Vec<String>,
    pub hits: i64,
    pub elapsed_secs: i64,
    /// 这一轮刚刚达到阈值、刚发出 DEADLOCK_WARNING
    pub newly_warned: bool,
    pub text: String,
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        KIND_CYCLE => "成环尝试",
        KIND_MUTUAL_WAIT => "消息互等",
        KIND_BLOCKED_PAIR => "双向阻塞",
        _ => "互锁",
    }
}

pub fn describe(kind: &str, parties: &[String], hits: i64, elapsed_secs: i64) -> String {
    let pair = match parties {
        [a, b, ..] => format!("{a} ↔ {b}"),
        [a] => a.clone(),
        _ => "?".to_string(),
    };
    format!(
        "⚠ 互锁 {pair} · {} · {hits} 次 / 已持续 {}",
        kind_label(kind),
        util::span(elapsed_secs.max(0))
    )
}

fn pair_key(kind: &str, parties: &[String]) -> String {
    format!("{kind}:{}", parties.join(":"))
}

fn get_watch(conn: &Connection, key: &str) -> Result<Option<Watch>> {
    let row = conn
        .query_row(
            "SELECT pair_key, kind, parties, first_seen_at, last_seen_at, hits, warned_at
               FROM deadlock_watches WHERE pair_key = ?1",
            params![key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            },
        )
        .optional()?;
    Ok(row.map(|(pair_key, kind, parties, first_seen_at, last_seen_at, hits, warned_at)| Watch {
        pair_key,
        kind,
        parties: serde_json::from_str(&parties).unwrap_or_default(),
        first_seen_at,
        last_seen_at,
        hits,
        warned_at,
    }))
}

fn all_watch_keys(conn: &Connection) -> Result<Vec<(String, String, i64)>> {
    let mut stmt = conn.prepare("SELECT pair_key, kind, last_seen_at FROM deadlock_watches")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn upsert_watch(conn: &Connection, kind: &str, parties: &[String], now: i64) -> Result<Watch> {
    let key = pair_key(kind, parties);
    match get_watch(conn, &key)? {
        Some(mut w) => {
            w.hits += 1;
            w.last_seen_at = now;
            conn.execute(
                "UPDATE deadlock_watches SET hits = ?1, last_seen_at = ?2 WHERE pair_key = ?3",
                params![w.hits, w.last_seen_at, w.pair_key],
            )?;
            Ok(w)
        }
        None => {
            let parties_json = serde_json::to_string(parties).unwrap_or_else(|_| "[]".into());
            conn.execute(
                "INSERT INTO deadlock_watches (pair_key, kind, parties, first_seen_at, last_seen_at, hits, warned_at)
                 VALUES (?1, ?2, ?3, ?4, ?4, 1, NULL)",
                params![key, kind, parties_json, now],
            )?;
            Ok(Watch {
                pair_key: key,
                kind: kind.to_string(),
                parties: parties.to_vec(),
                first_seen_at: now,
                last_seen_at: now,
                hits: 1,
                warned_at: None,
            })
        }
    }
}

fn reached(w: &Watch, th: Threshold, now: i64) -> bool {
    w.hits >= th.warn_repeats || now - w.first_seen_at >= th.warn_after_secs
}

fn project_id(conn: &Connection) -> String {
    conn.query_row("SELECT id FROM projects LIMIT 1", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// 达到阈值且还没告警过：写一次 DEADLOCK_WARNING、通知双方与主理人，并记下 warned_at。
fn maybe_warn(
    conn: &Connection,
    actor_id: &str,
    watch: &Watch,
    th: Threshold,
    now: i64,
    mut recipients: Vec<String>,
) -> Result<Option<Warning>> {
    if watch.warned_at.is_some() || !reached(watch, th, now) {
        return Ok(None);
    }
    let elapsed = now - watch.first_seen_at;
    let text = describe(&watch.kind, &watch.parties, watch.hits, elapsed);
    if let Some(steward) = crate::steward::steward_id(conn)? {
        recipients.push(steward);
    }
    // 不排除操作者本人：成环尝试的人往往就是当事一方，他更该收到这条告警
    recipients.retain(|r| !r.is_empty());
    recipients.sort();
    recipients.dedup();

    let event_id = events::append(
        conn,
        "DEADLOCK_WARNING",
        actor_id,
        "project",
        &project_id(conn),
        json!({
            "pair_key": watch.pair_key,
            "kind": watch.kind,
            "parties": watch.parties,
            "hits": watch.hits,
            "elapsed_secs": elapsed,
            "text": text,
            "advice": ESCALATE_HINT,
        }),
    )?;
    events::notify(conn, event_id, &recipients)?;
    conn.execute(
        "UPDATE deadlock_watches SET warned_at = ?1 WHERE pair_key = ?2",
        params![now, watch.pair_key],
    )?;
    Ok(Some(Warning {
        kind: watch.kind.clone(),
        parties: watch.parties.clone(),
        hits: watch.hits,
        elapsed_secs: elapsed,
        newly_warned: true,
        text,
    }))
}

/// 成环尝试：depend 当场拒绝之前调用（在同一个事务里）。
/// 记一次 watch；达到阈值就写 DEADLOCK_WARNING。返回新达到阈值的告警。
pub fn record_cycle(
    conn: &Connection,
    actor_id: &str,
    task: &Task,
    upstream: &Task,
    th: Threshold,
    now: i64,
) -> Result<Option<Warning>> {
    let mut parties = vec![task.code.clone(), upstream.code.clone()];
    parties.sort();
    let parties = dedupe(parties);
    let watch = upsert_watch(conn, KIND_CYCLE, &parties, now)?;
    let mut recipients = Vec::new();
    for t in [task, upstream] {
        if let Some(assignee) = &t.assignee {
            recipients.push(assignee.clone());
        }
        recipients.push(t.created_by.clone());
    }
    let newly = maybe_warn(conn, actor_id, &watch, th, now, recipients)?;
    if newly.is_some() {
        return Ok(newly);
    }
    // 之前已经告警过：这次尝试虽不重复发事件，但错误里仍要把当前告警带出去
    if watch.warned_at.is_some() {
        let elapsed = now - watch.first_seen_at;
        return Ok(Some(Warning {
            kind: watch.kind.clone(),
            parties: watch.parties.clone(),
            hits: watch.hits,
            elapsed_secs: elapsed,
            newly_warned: false,
            text: describe(&watch.kind, &watch.parties, watch.hits, elapsed),
        }));
    }
    Ok(None)
}

fn dedupe(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

fn agent_id_by_name(conn: &Connection, name: &str) -> Option<String> {
    conn.query_row("SELECT id FROM agents WHERE name = ?1", params![name], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

struct Signal {
    kind: &'static str,
    parties: Vec<String>,
    recipients: Vec<String>,
}

fn collect_signals(conn: &Connection) -> Result<Vec<Signal>> {
    let mut signals: Vec<Signal> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    // 1) 消息层互等
    if let Ok(threads) = views::open_threads_all(conn) {
        for (a, b) in views::mutual_waits_all(&threads) {
            if a == "?" || b == "?" || a == b {
                continue;
            }
            let parties = dedupe(vec![a.clone(), b.clone()]);
            let key = pair_key(KIND_MUTUAL_WAIT, &parties);
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let mut recipients = Vec::new();
            for name in &parties {
                if let Some(id) = agent_id_by_name(conn, name) {
                    recipients.push(id);
                }
            }
            signals.push(Signal { kind: KIND_MUTUAL_WAIT, parties, recipients });
        }
    }

    // 2) 双向阻塞：两张 blocked 卡的 reason 互相引用对方编号
    let mut stmt = conn.prepare(
        "SELECT code, block_reason, COALESCE(assignee, ''), created_by
           FROM tasks
          WHERE status = 'blocked' AND block_reason IS NOT NULL AND block_reason <> ''",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut blocked: Vec<(String, String, String, String)> = Vec::new();
    for row in rows {
        blocked.push(row?);
    }
    let index: HashMap<String, usize> =
        blocked.iter().enumerate().map(|(i, b)| (b.0.clone(), i)).collect();
    let refs: Vec<Vec<String>> = blocked.iter().map(|b| task_codes_in(&b.1)).collect();
    for i in 0..blocked.len() {
        for code in &refs[i] {
            if code == &blocked[i].0 {
                continue;
            }
            let Some(&j) = index.get(code) else { continue };
            if !refs[j].contains(&blocked[i].0) {
                continue;
            }
            let parties = dedupe(vec![blocked[i].0.clone(), blocked[j].0.clone()]);
            let key = pair_key(KIND_BLOCKED_PAIR, &parties);
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let mut recipients = Vec::new();
            for (_, _, assignee, created_by) in [&blocked[i], &blocked[j]] {
                if !assignee.is_empty() {
                    recipients.push(assignee.clone());
                }
                recipients.push(created_by.clone());
            }
            signals.push(Signal { kind: KIND_BLOCKED_PAIR, parties, recipients });
        }
    }

    Ok(signals)
}

/// tick 里调用：把当前看到的互锁信号全部记一次，清理已经不存在的信号，
/// 达到阈值的升级为 DEADLOCK_WARNING。返回当前需要展示的告警（新告警 + 仍活跃的旧告警）。
pub fn scan(conn: &Connection, actor: &Agent, th: Threshold, now: i64) -> Result<Vec<Warning>> {
    let signals = collect_signals(conn)?;
    let current_keys: Vec<String> =
        signals.iter().map(|s| pair_key(s.kind, &s.parties)).collect();

    // 清理已经不存在的信号。cycle 是历史事件型信号，过了窗口才清；其他信号消失了就清。
    for (key, kind, last_seen_at) in all_watch_keys(conn)? {
        if current_keys.contains(&key) {
            continue;
        }
        if kind == KIND_CYCLE && now - last_seen_at <= th.warn_after_secs {
            continue;
        }
        conn.execute("DELETE FROM deadlock_watches WHERE pair_key = ?1", params![key])?;
    }

    let mut out: Vec<Warning> = Vec::new();
    for s in &signals {
        let watch = upsert_watch(conn, s.kind, &s.parties, now)?;
        if let Some(w) = maybe_warn(conn, &actor.id, &watch, th, now, s.recipients.clone())? {
            out.push(w);
            continue;
        }
        // 已经告警过、信号仍在：继续展示，提醒它还没解
        if watch.warned_at.is_some() {
            out.push(Warning {
                kind: watch.kind.clone(),
                parties: watch.parties.clone(),
                hits: watch.hits,
                elapsed_secs: now - watch.first_seen_at,
                newly_warned: false,
                text: describe(&watch.kind, &watch.parties, watch.hits, now - watch.first_seen_at),
            });
        }
    }
    Ok(out)
}

/// 只读：board 上展示已告警或已达阈值的互锁。不写库、不发通知。
pub fn active_warnings(conn: &Connection, th: Threshold, now: i64) -> Result<Vec<Warning>> {
    let mut stmt = conn.prepare(
        "SELECT pair_key FROM deadlock_watches
          ORDER BY warned_at IS NULL, first_seen_at",
    )?;
    let keys = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for key in keys {
        let Some(w) = get_watch(conn, &key)? else { continue };
        if w.warned_at.is_some() || reached(&w, th, now) {
            let elapsed = now - w.first_seen_at;
            out.push(Warning {
                kind: w.kind.clone(),
                parties: w.parties.clone(),
                hits: w.hits,
                elapsed_secs: elapsed,
                newly_warned: false,
                text: describe(&w.kind, &w.parties, w.hits, elapsed),
            });
        }
    }
    Ok(out)
}

/// 从一段文字里提取 TASK-### 编号（大小写不敏感，规范成大写三位数，去重、保持出现顺序）
pub fn task_codes_in(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i + 5 <= chars.len() {
        let head: String = chars[i..i + 5].iter().collect::<String>().to_ascii_uppercase();
        if head == "TASK-" {
            let start = i + 5;
            let mut j = start;
            while j < chars.len() && chars[j].is_ascii_digit() && j - start < 5 {
                j += 1;
            }
            if j > start {
                let digits: String = chars[start..j].iter().collect();
                if let Ok(n) = digits.parse::<u32>() {
                    let code = format!("TASK-{n:03}");
                    if !out.contains(&code) {
                        out.push(code);
                    }
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}
