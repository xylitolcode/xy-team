//! 渲染：七个页签，每页只放该页该看的东西。
//!
//! 给人看的界面和给 Agent 的输出，优先级是反的：Agent 关心「我欠谁」，
//! 人关心「谁卡住了、要我拍什么板」。所以第一页是「需要你」，不是任务列表。

use super::data::{Attention, Level};
use super::{App, TAB_AGENTS, TAB_DECISIONS, TAB_EVENTS, TAB_MESSAGES, TAB_OVERVIEW, TAB_TASKS, TABS};
use crate::agents::Agent;
use crate::tasks::Task;
use crate::util::ago;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Gauge, List, ListItem, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, Tabs, Wrap,
};
use ratatui::Frame;

const C_STUCK: Color = Color::Red;
const C_WAIT: Color = Color::Yellow;
const C_INFO: Color = Color::Cyan;
const C_OK: Color = Color::Green;
const C_MUTED: Color = Color::DarkGray;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let warn_lines = app.snap.warnings.len() as u16;
    let [head, warn, tabs, body, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(warn_lines),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    draw_head(frame, head, app);
    if warn_lines > 0 {
        let lines: Vec<Line> = app
            .snap
            .warnings
            .iter()
            .map(|w| Line::from(Span::styled(format!(" ⚠ {w}"), Style::new().fg(C_WAIT))))
            .collect();
        frame.render_widget(Paragraph::new(lines), warn);
    }
    draw_tabs(frame, tabs, app);

    match app.tab {
        TAB_OVERVIEW => draw_overview(frame, body, app),
        TAB_TASKS => draw_tasks(frame, body, app),
        TAB_AGENTS => draw_agents(frame, body, app),
        TAB_MESSAGES => draw_messages(frame, body, app),
        TAB_EVENTS => draw_events(frame, body, app),
        TAB_DECISIONS => draw_decisions(frame, body, app),
        _ => draw_pits(frame, body, app),
    }

    draw_foot(frame, foot, app);

    if app.help {
        draw_help(frame);
    }
}

// ---------------------------------------------------------------- 顶栏 / 页签 / 底栏

fn draw_head(frame: &mut Frame, area: Rect, app: &App) {
    let (done, total) = app.snap.progress();
    let mut spans = vec![
        Span::styled(
            format!(" {} ", app.snap.project_name),
            Style::new().add_modifier(Modifier::BOLD).reversed(),
        ),
        Span::raw(" "),
    ];
    match &app.snap.mode {
        Some(m) => {
            spans.push(Span::raw("模式 "));
            spans.push(Span::styled(
                m.locked.as_str(),
                Style::new().fg(if m.locked == crate::mode::Mode::Auto { C_MUTED } else { C_INFO }),
            ));
            spans.push(Span::raw(" → "));
            spans.push(Span::styled(
                m.effective.label(),
                Style::new().add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        }
        None => spans.push(Span::styled("模式 ?  ", Style::new().fg(C_MUTED))),
    }
    spans.push(Span::raw(format!("完成 {done}/{total}  ")));
    let schema_stale = app.snap.schema < app.snap.schema_latest;
    spans.push(Span::styled(
        format!(
            "schema v{}{}  ",
            app.snap.schema,
            if schema_stale {
                format!("（本程序按 v{} 读）", app.snap.schema_latest)
            } else {
                String::new()
            }
        ),
        Style::new().fg(if schema_stale { C_WAIT } else { C_MUTED }),
    ));
    spans.push(Span::styled(
        format!("刷新于 {}", ago(app.snap.at)),
        Style::new().fg(C_MUTED),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_tabs(frame: &mut Frame, area: Rect, app: &App) {
    let titles: Vec<Line> = TABS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let count = app.len_of(i);
            let label = match i {
                TAB_OVERVIEW if count > 0 => format!("{} {} ({count})", i + 1, name),
                TAB_OVERVIEW => format!("{} {}", i + 1, name),
                _ => format!("{} {} {count}", i + 1, name),
            };
            Line::from(label)
        })
        .collect();
    let tabs = Tabs::new(titles)
        .select(app.tab)
        .divider(Span::styled("│", Style::new().fg(C_MUTED)))
        .highlight_style(Style::new().add_modifier(Modifier::BOLD).fg(C_INFO));
    frame.render_widget(tabs, area);
}

fn draw_foot(frame: &mut Frame, area: Rect, app: &App) {
    let keys: &[(&str, &str)] = &[
        ("1-7/Tab", "切页"),
        ("↑↓/jk", "选择"),
        ("r", "刷新"),
        ("f", if app.follow { "跟随:开" } else { "跟随:关" }),
        ("?", "帮助"),
        ("q", "退出"),
    ];
    let mut spans = Vec::new();
    for (key, label) in keys {
        spans.push(Span::styled(format!(" {key} "), Style::new().fg(C_INFO)));
        spans.push(Span::styled(format!("{label}  "), Style::new().fg(C_MUTED)));
    }
    spans.push(Span::styled(" 只读 · 不写库 ", Style::new().fg(C_MUTED).italic()));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_help(frame: &mut Frame) {
    let lines = vec![
        Line::from("team tui 是只读看板：只看不改，不会推进任何游标、不会标记通知已读。"),
        Line::from(""),
        Line::from("  1-7 / Tab / ←→ / hl   切页签"),
        Line::from("  ↑↓ / jk               上下选择"),
        Line::from("  PgUp / PgDn           翻十行"),
        Line::from("  g / G                 跳到首行 / 末行"),
        Line::from("  r                     立刻刷新（平时自动跟事件刷新）"),
        Line::from("  f                     事件流是否跟随最新"),
        Line::from("  q / Esc / Ctrl-C      退出"),
        Line::from(""),
        Line::from("要改任务、消息、决策，请用对应的 team 命令。"),
    ];
    let area = centered(frame.area(), 68, 15);
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(" 帮助 "))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}

// ---------------------------------------------------------------- 1 总览

fn draw_overview(frame: &mut Frame, area: Rect, app: &mut App) {
    let [left, right] = Layout::horizontal([Constraint::Percentage(56), Constraint::Percentage(44)])
        .areas(area);

    // 左：需要你
    let items: Vec<ListItem> = if app.snap.attention.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "  没有需要你介入的事。任务在正常流转。",
            Style::new().fg(C_OK),
        )))]
    } else {
        app.snap
            .attention
            .iter()
            .map(|a| attention_item(a, left.width))
            .collect()
    };
    let title = if app.snap.attention.is_empty() {
        " 需要你 ".to_string()
    } else {
        format!(" 需要你 · {} ", app.snap.attention.len())
    };
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::new().reversed())
        .highlight_symbol("▌");
    frame.render_stateful_widget(list, left, &mut app.attention);

    // 右：选中项的说明 + 模式 + 里程碑
    let [detail_area, mode_area, ms_area] = Layout::vertical([
        Constraint::Min(5),
        Constraint::Length(7),
        Constraint::Min(4),
    ])
    .areas(right);

    let detail = match app.attention.selected().and_then(|i| app.snap.attention.get(i)) {
        Some(a) => {
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(format!("[{}] ", a.tag), level_style(a.level)),
                    Span::styled(a.text.clone(), Style::new().add_modifier(Modifier::BOLD)),
                ]),
                Line::from(""),
                Line::from(Span::styled(a.why.clone(), Style::new().fg(C_MUTED))),
            ];
            if let Some(code) = &a.ref_code {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    format!("关联：{code}"),
                    Style::new().fg(C_INFO),
                )));
            }
            lines
        }
        None => vec![Line::from(Span::styled(
            "选中左边一条，看它为什么需要你。",
            Style::new().fg(C_MUTED),
        ))],
    };
    frame.render_widget(
        Paragraph::new(detail)
            .block(Block::default().borders(Borders::ALL).title(" 这件事 "))
            .wrap(Wrap { trim: false }),
        detail_area,
    );

    let mode_lines = match &app.snap.mode {
        Some(m) => {
            let mut lines = vec![Line::from(vec![
                Span::raw("锁定 "),
                Span::styled(m.locked.as_str(), Style::new().fg(C_INFO)),
                Span::raw("  生效 "),
                Span::styled(
                    m.effective.label(),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
            ])];
            if m.evidence.is_empty() {
                lines.push(Line::from(Span::styled(
                    "判据：这会儿没有别人在动",
                    Style::new().fg(C_MUTED),
                )));
            } else {
                for e in &m.evidence {
                    lines.push(Line::from(Span::styled(
                        format!("判据：{e}"),
                        Style::new().fg(C_MUTED),
                    )));
                }
            }
            if let Some(hint) = &m.mismatch {
                lines.push(Line::from(Span::styled(hint.clone(), Style::new().fg(C_WAIT))));
            }
            lines
        }
        None => vec![Line::from(Span::styled(
            "模式读不出来（库可能是旧版本）",
            Style::new().fg(C_MUTED),
        ))],
    };
    frame.render_widget(
        Paragraph::new(mode_lines)
            .block(Block::default().borders(Borders::ALL).title(" 协作模式 "))
            .wrap(Wrap { trim: false }),
        mode_area,
    );

    let ms_lines: Vec<Line> = if app.snap.milestones.is_empty() {
        vec![Line::from(Span::styled(
            "没有里程碑。任务可以无限拆下去。",
            Style::new().fg(C_MUTED),
        ))]
    } else {
        app.snap
            .milestones
            .iter()
            .map(|m| {
                Line::from(vec![
                    Span::styled(
                        format!("{} ", m.code),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(m.title.clone()),
                    Span::styled(
                        format!("  {}/{}", m.task_done, m.task_total),
                        Style::new().fg(C_MUTED),
                    ),
                    if m.is_locked() {
                        Span::styled("  已锁定", Style::new().fg(C_WAIT))
                    } else {
                        Span::raw("")
                    },
                ])
            })
            .collect()
    };
    frame.render_widget(
        Paragraph::new(ms_lines)
            .block(Block::default().borders(Borders::ALL).title(" 里程碑 "))
            .wrap(Wrap { trim: false }),
        ms_area,
    );
}

fn attention_item(a: &Attention, _width: u16) -> ListItem<'static> {
    ListItem::new(vec![
        Line::from(vec![
            Span::styled(format!("{} ", level_mark(a.level)), level_style(a.level)),
            Span::styled(format!("{:<6}", a.tag), level_style(a.level)),
            Span::raw(a.text.clone()),
        ]),
        Line::from(Span::styled(
            format!("      {}", truncate(&a.why, 72)),
            Style::new().fg(C_MUTED),
        )),
    ])
}

fn level_style(level: Level) -> Style {
    Style::new().fg(match level {
        Level::Stuck => C_STUCK,
        Level::Waiting => C_WAIT,
        Level::Info => C_INFO,
    })
}

fn level_mark(level: Level) -> &'static str {
    match level {
        Level::Stuck => "●",
        Level::Waiting => "◐",
        Level::Info => "○",
    }
}

// ---------------------------------------------------------------- 2 任务

fn draw_tasks(frame: &mut Frame, area: Rect, app: &mut App) {
    let [left, right] = Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
        .areas(area);

    let rows: Vec<Row> = app
        .snap
        .tasks
        .iter()
        .map(|t| {
            Row::new(vec![
                Cell::from(t.code.clone()),
                Cell::from(status_badge(&t.status)),
                Cell::from(priority_badge(&t.priority)),
                Cell::from(t.assignee_display()),
                Cell::from(t.title.clone()),
                Cell::from(ago(t.updated_at)).style(Style::new().fg(C_MUTED)),
            ])
        })
        .collect();

    let counts = format!(
        "进行中 {} · 已认领 {} · 待认领 {} · 阻塞 {} · 待审核 {} · 完成 {}",
        app.snap.count("in_progress"),
        app.snap.count("claimed"),
        app.snap.count("available"),
        app.snap.count("blocked"),
        app.snap.count("submitted") + app.snap.count("reviewing"),
        app.snap.count("completed"),
    );
    let table = Table::new(
        rows,
        [
            Constraint::Length(10),
            Constraint::Length(8),
            Constraint::Length(7),
            Constraint::Length(14),
            Constraint::Min(12),
            Constraint::Length(8),
        ],
    )
    .header(
        Row::new(vec!["编号", "状态", "优先级", "负责人", "标题", "更新"])
            .style(Style::new().add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" 任务 · {counts} ")),
    )
    .row_highlight_style(Style::new().reversed())
    .highlight_symbol("▌");
    frame.render_stateful_widget(table, left, &mut app.tasks);

    let selected = app.tasks.selected().and_then(|i| app.snap.tasks.get(i));
    frame.render_widget(
        Paragraph::new(task_detail(selected, app))
            .block(Block::default().borders(Borders::ALL).title(" 详情 "))
            .wrap(Wrap { trim: false }),
        right,
    );
}

fn task_detail(task: Option<&Task>, app: &App) -> Vec<Line<'static>> {
    let Some(t) = task else {
        return vec![Line::from(Span::styled(
            "还没有任务。team task create \"标题\" --role <角色>",
            Style::new().fg(C_MUTED),
        ))];
    };
    let mut lines = vec![
        Line::from(Span::styled(
            format!("{} {}", t.code, t.title),
            Style::new().add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::raw("状态 "),
            status_badge(&t.status),
            Span::raw("  优先级 "),
            priority_badge(&t.priority),
            Span::raw(format!("  角色 {}", t.role.clone().unwrap_or_else(|| "—".into()))),
        ]),
        Line::from(format!(
            "负责人 {}  审核 {}",
            t.assignee_display(),
            match t.review_mode.as_str() {
                "self" => "自己验",
                "auto" => "提交即完成",
                _ => "他人验收",
            }
        )),
    ];
    if let Some(reason) = &t.block_reason {
        lines.push(Line::from(Span::styled(
            format!("阻塞原因：{reason}"),
            Style::new().fg(C_STUCK),
        )));
    }
    if t.subtask_total > 0 {
        lines.push(Line::from(format!(
            "子任务：{} 个，其中 {} 个没收尾",
            t.subtask_total, t.subtask_open
        )));
    }
    if let Some(ms) = &t.milestone_code {
        lines.push(Line::from(format!("里程碑：{ms}")));
    }
    if !t.participants.is_empty() {
        let names: Vec<String> = t.participants.iter().map(|p| p.display()).collect();
        lines.push(Line::from(format!("参与者：{}", names.join("、"))));
    }
    if !t.description.trim().is_empty() {
        lines.push(Line::from(""));
        for l in t.description.trim().lines() {
            lines.push(Line::from(l.to_string()));
        }
    }
    if !t.acceptance_criteria.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "验收标准",
            Style::new().add_modifier(Modifier::BOLD),
        )));
        for c in &t.acceptance_criteria {
            lines.push(Line::from(format!("  · {c}")));
        }
    }
    if let Some(deps) = app.snap.deps.get(&t.code) {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "依赖",
            Style::new().add_modifier(Modifier::BOLD),
        )));
        for d in deps {
            let open = crate::deps::is_open(&d.depends_on_status);
            lines.push(Line::from(vec![
                Span::raw(format!("  · {} [{}] ", d.depends_on_code, d.dependency_type)),
                Span::raw(d.depends_on_title.clone()),
                Span::styled(
                    format!("  {}", d.depends_on_status),
                    Style::new().fg(if open { C_STUCK } else { C_OK }),
                ),
            ]));
        }
    }
    let events: Vec<&String> = app
        .snap
        .events
        .iter()
        .zip(app.snap.event_lines.iter())
        .filter(|(e, _)| e.entity_id == t.id)
        .map(|(_, line)| line)
        .take(6)
        .collect();
    if !events.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "近期事件",
            Style::new().add_modifier(Modifier::BOLD),
        )));
        for e in events {
            lines.push(Line::from(Span::styled(
                format!("  {e}"),
                Style::new().fg(C_MUTED),
            )));
        }
    }
    lines
}

fn status_badge(status: &str) -> Span<'static> {
    // 未知状态不原样透传：那是库里的值，不该出现在给人看的徽标上
    let (label, color) = match status {
        "available" => ("待认领", C_MUTED),
        "claimed" => ("已认领", C_INFO),
        "in_progress" => ("进行中", C_INFO),
        "blocked" => ("阻塞", C_STUCK),
        "submitted" => ("待审核", C_WAIT),
        "reviewing" => ("审核中", C_WAIT),
        "completed" => ("已完成", C_OK),
        "cancelled" => ("已取消", C_MUTED),
        _ => ("?", C_MUTED),
    };
    Span::styled(label, Style::new().fg(color))
}

fn priority_badge(priority: &str) -> Span<'static> {
    let (label, color) = match priority {
        "urgent" => ("urgent", C_STUCK),
        "high" => ("high", C_WAIT),
        "normal" => ("normal", C_MUTED),
        _ => ("low", C_MUTED),
    };
    Span::styled(label, Style::new().fg(color))
}

// ---------------------------------------------------------------- 3 队友

fn draw_agents(frame: &mut Frame, area: Rect, app: &mut App) {
    let now = app.snap.at;
    let rows: Vec<Row> = app
        .snap
        .agents
        .iter()
        .map(|a| {
            let open = app
                .snap
                .tasks
                .iter()
                .filter(|t| t.assignee.as_deref() == Some(a.id.as_str()))
                .filter(|t| matches!(t.status.as_str(), "claimed" | "in_progress" | "blocked"))
                .count();
            Row::new(vec![
                Cell::from(a.display()),
                Cell::from(a.role.clone().unwrap_or_else(|| "—".into())),
                Cell::from(agent_status(a, now)),
                Cell::from(if open > 0 {
                    format!("{open} 张没交")
                } else {
                    "—".into()
                })
                .style(Style::new().fg(if open > 0 { C_WAIT } else { C_MUTED })),
                Cell::from(ago(a.last_seen_at)).style(Style::new().fg(C_MUTED)),
                Cell::from(a.duty_note().unwrap_or_default()),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(20),
            Constraint::Length(12),
            Constraint::Length(10),
            Constraint::Length(12),
            Constraint::Length(10),
            Constraint::Min(10),
        ],
    )
    .header(
        Row::new(vec!["名字", "角色", "状态", "手上的卡", "最近活跃", "说明"])
            .style(Style::new().add_modifier(Modifier::BOLD)),
    )
    .block(Block::default().borders(Borders::ALL).title(" 队友 "))
    .row_highlight_style(Style::new().reversed())
    .highlight_symbol("▌");
    frame.render_stateful_widget(table, area, &mut app.agents);
}

fn agent_status(a: &Agent, now: i64) -> Span<'static> {
    let label = a.status_label(now);
    let color = match label {
        "off" => C_WAIT,
        "offline" => C_MUTED,
        "working" => C_OK,
        "blocked" => C_STUCK,
        "waiting" => C_WAIT,
        _ => C_INFO,
    };
    Span::styled(label.to_string(), Style::new().fg(color))
}

// ---------------------------------------------------------------- 4 消息

fn draw_messages(frame: &mut Frame, area: Rect, app: &mut App) {
    let [top, bottom] = Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)])
        .areas(area);

    let rows: Vec<Row> = app
        .snap
        .threads
        .iter()
        .map(|t| {
            Row::new(vec![
                Cell::from(t.from_name.clone()),
                Cell::from(t.to_name.clone()),
                Cell::from(t.msg_type.clone()).style(Style::new().fg(C_INFO)),
                Cell::from(t.subject.clone()),
                Cell::from(t.task_code.clone().unwrap_or_else(|| "—".into())),
                Cell::from(format!("{} 轮", t.count)),
                Cell::from(ago(t.created_at)).style(Style::new().fg(C_MUTED)),
            ])
        })
        .collect();
    let dead = if app.snap.deadlocks.is_empty() {
        String::new()
    } else {
        format!(" · 互等 {} 对", app.snap.deadlocks.len())
    };
    let table = Table::new(
        rows,
        [
            Constraint::Length(14),
            Constraint::Length(14),
            Constraint::Length(12),
            Constraint::Min(14),
            Constraint::Length(10),
            Constraint::Length(6),
            Constraint::Length(8),
        ],
    )
    .header(
        Row::new(vec!["发起", "等谁回", "类型", "主题", "任务", "往来", "多久"])
            .style(Style::new().add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" 没闭环的会话 · {}{dead} ", app.snap.threads.len())),
    )
    .row_highlight_style(Style::new().reversed())
    .highlight_symbol("▌");
    frame.render_stateful_widget(table, top, &mut app.threads);

    // 下半：选中会话的往来原文
    let selected = app.threads.selected().and_then(|i| app.snap.threads.get(i));
    let lines: Vec<Line> = match selected {
        Some(t) => {
            let mut out = vec![
                Line::from(vec![
                    Span::styled(
                        format!("{} → {} ", t.from_name, t.to_name),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("「{}」", t.subject)),
                ]),
                Line::from(Span::styled(
                    format!(
                        "他要对方回：{}",
                        t.expects.clone().unwrap_or_else(|| "（没说）".into())
                    ),
                    Style::new().fg(C_MUTED),
                )),
                Line::from(""),
            ];
            let root = t.root.clone();
            for m in app
                .snap
                .messages
                .iter()
                .filter(|m| m.root_id.as_deref() == Some(root.as_str()) || m.id == root)
            {
                out.push(Line::from(vec![
                    Span::styled(format!("{} ", m.code), Style::new().fg(C_MUTED)),
                    Span::styled(
                        format!("{} → {} ", m.from_name.clone().unwrap_or_default(), m.to_name.clone().unwrap_or_default()),
                        Style::new().fg(C_INFO),
                    ),
                    Span::raw(format!("[{}] ", m.status)),
                    Span::raw(m.subject.clone()),
                ]));
                if !m.body.trim().is_empty() {
                    for l in m.body.trim().lines() {
                        out.push(Line::from(Span::styled(
                            format!("    {l}"),
                            Style::new().fg(C_MUTED),
                        )));
                    }
                }
            }
            out
        }
        None => vec![Line::from(Span::styled(
            "没有未闭环的会话。消息都结掉了。",
            Style::new().fg(C_OK),
        ))],
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(" 往来 "))
            .wrap(Wrap { trim: false }),
        bottom,
    );
}

// ---------------------------------------------------------------- 5 事件

fn draw_events(frame: &mut Frame, area: Rect, app: &mut App) {
    let items: Vec<ListItem> = app
        .snap
        .event_lines
        .iter()
        .map(|l| ListItem::new(Line::from(l.clone())))
        .collect();
    let follow = if app.follow { "跟随最新" } else { "已停住" };
    let title = format!(" 事件流 · {} 条 · {follow} ", app.snap.event_lines.len());
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::new().reversed())
        .highlight_symbol("▌");
    frame.render_stateful_widget(list, area, &mut app.events);

    let len = app.snap.event_lines.len();
    if len > 0 {
        let mut state = ScrollbarState::new(len).position(app.events.selected().unwrap_or(0));
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(None)
                .thumb_symbol("▐"),
            area,
            &mut state,
        );
    }
}

// ---------------------------------------------------------------- 6 决策

fn draw_decisions(frame: &mut Frame, area: Rect, app: &mut App) {
    let [left, right] = Layout::horizontal([Constraint::Percentage(52), Constraint::Percentage(48)])
        .areas(area);

    let rows: Vec<Row> = app
        .snap
        .decisions
        .iter()
        .map(|d| {
            Row::new(vec![
                Cell::from(d.code.clone().unwrap_or_else(|| "—".into())),
                Cell::from(decision_badge(&d.status)),
                Cell::from(d.scope.clone()).style(Style::new().fg(C_MUTED)),
                Cell::from(d.title.clone()),
                Cell::from(format!("v{}", d.version)).style(Style::new().fg(C_MUTED)),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Length(12),
            Constraint::Min(12),
            Constraint::Length(4),
        ],
    )
    .header(
        Row::new(vec!["编号", "状态", "范围", "标题", "版本"])
            .style(Style::new().add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" 决策 · {} ", app.snap.decisions.len())),
    )
    .row_highlight_style(Style::new().reversed())
    .highlight_symbol("▌");
    frame.render_stateful_widget(table, left, &mut app.decisions);

    let selected = app.decisions.selected().and_then(|i| app.snap.decisions.get(i));
    let lines: Vec<Line> = match selected {
        Some(d) => {
            let mut out = vec![
                Line::from(Span::styled(
                    d.title.clone(),
                    Style::new().add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    format!(
                        "{} · {} · {} 提出 · {}",
                        d.status,
                        d.scope,
                        d.created_by_name.clone().unwrap_or_else(|| "?".into()),
                        ago(d.created_at)
                    ),
                    Style::new().fg(C_MUTED),
                )),
                Line::from(""),
            ];
            for l in d.content.trim().lines() {
                out.push(Line::from(l.to_string()));
            }
            out
        }
        None => vec![Line::from(Span::styled(
            "还没有决策。team decision propose \"标题\"",
            Style::new().fg(C_MUTED),
        ))],
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(" 内容 "))
            .wrap(Wrap { trim: false }),
        right,
    );
}

fn decision_badge(status: &str) -> Span<'static> {
    let (label, color) = match status {
        "accepted" => ("已定", C_OK),
        "proposed" => ("待定", C_WAIT),
        "rejected" => ("否决", C_MUTED),
        "superseded" => ("已废", C_MUTED),
        _ => ("?", C_MUTED),
    };
    Span::styled(label, Style::new().fg(color))
}

// ---------------------------------------------------------------- 7 坑板

fn draw_pits(frame: &mut Frame, area: Rect, app: &mut App) {
    let [left, right] = Layout::horizontal([Constraint::Percentage(48), Constraint::Percentage(52)])
        .areas(area);

    let rows: Vec<Row> = app
        .snap
        .pits
        .iter()
        .map(|p| {
            Row::new(vec![
                Cell::from(p.code.clone()),
                Cell::from(if p.status == "open" {
                    Span::styled("未填", Style::new().fg(C_WAIT))
                } else {
                    Span::styled("已填", Style::new().fg(C_OK))
                }),
                Cell::from(p.title.clone()),
                Cell::from(p.created_by_name.clone().unwrap_or_else(|| "—".into())),
                Cell::from(ago(p.created_at)).style(Style::new().fg(C_MUTED)),
            ])
        })
        .collect();
    let open = app.snap.pits.iter().filter(|p| p.status == "open").count();
    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Length(6),
            Constraint::Min(12),
            Constraint::Length(14),
            Constraint::Length(8),
        ],
    )
    .header(
        Row::new(vec!["编号", "状态", "标题", "记录人", "记于"])
            .style(Style::new().add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" 坑板 · 未填 {open} / 共 {} ", app.snap.pits.len())),
    )
    .row_highlight_style(Style::new().reversed())
    .highlight_symbol("▌");
    frame.render_stateful_widget(table, left, &mut app.pits);

    let selected = app.pits.selected().and_then(|i| app.snap.pits.get(i));
    let lines: Vec<Line> = match selected {
        Some(p) => {
            let mut out = vec![
                Line::from(Span::styled(
                    p.title.clone(),
                    Style::new().add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    format!(
                        "{} 记于 {} · {} 字",
                        p.created_by_name.clone().unwrap_or_else(|| "?".into()),
                        ago(p.created_at),
                        p.body_chars()
                    ),
                    Style::new().fg(C_MUTED),
                )),
            ];
            if !p.tags.is_empty() {
                out.push(Line::from(Span::styled(
                    format!("标签：{}", p.tags.join("、")),
                    Style::new().fg(C_INFO),
                )));
            }
            out.push(Line::from(""));
            for l in p.body.trim().lines() {
                out.push(Line::from(l.to_string()));
            }
            if let Some(by) = &p.resolved_by_name {
                out.push(Line::from(""));
                out.push(Line::from(Span::styled(
                    format!("{} 填于 {}", by, p.resolved_at.map(ago).unwrap_or_default()),
                    Style::new().fg(C_OK),
                )));
            }
            out
        }
        None => vec![Line::from(Span::styled(
            "坑板是空的。踩了坑就记一条：team pit add \"一句话说清\" --body \"现象 + 绕法\"",
            Style::new().fg(C_MUTED),
        ))],
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(" 现象与绕法 "))
            .wrap(Wrap { trim: false }),
        right,
    );
}

// ---------------------------------------------------------------- 小工具

/// 按显示宽度截断，CJK 算两格。中英混排不按字符数切，否则中文会被切歪
fn truncate(text: &str, max_width: usize) -> String {
    if crate::util::display_width(text) <= max_width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if width + w > max_width.saturating_sub(1) {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push('…');
    out
}

/// 顶部进度条用：留一个 gauge 给总览右侧太占地方，这里只在底栏文字里说
#[allow(dead_code)]
fn progress_gauge(done: usize, total: usize) -> Gauge<'static> {
    let ratio = if total == 0 { 0.0 } else { done as f64 / total as f64 };
    Gauge::default()
        .ratio(ratio.clamp(0.0, 1.0))
        .label(format!("{done}/{total}"))
}
