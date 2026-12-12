//! `team tui`：给**人**看的只读看板。
//!
//! 三条硬规矩，违反任何一条都是在偷别人的东西：
//!
//! 1. **只读连接**。走 [`crate::db::open_readonly`]，不迁移、不建表。库比二进制
//!    旧时宁可少显示一栏并在顶部提示，也绝不顺手写一把。
//! 2. **不带身份**。不调 `auth::authenticate` —— 它内部会 `agents::touch` 写
//!    `last_seen_at`，把一个纯观察者变成「还在动」的活跃参与者，模式判据和队友
//!    状态都会因此失真。
//! 3. **不碰任何游标和通知**。不推进 `agent_event_cursors` / `agent_tail_cursors`，
//!    不把 `notifications` 置为 acknowledged。观察者看了一眼，不等于 Agent 收到了。
//!
//! 刷新靠 `state/wake` 的 mtime（`events::append` 落事件时会摸它），外加一个兜底
//! 间隔，防止对手是不知道唤醒文件的旧版本二进制。

mod data;
mod render;

use crate::db;
use crate::error::{AppError, ErrorCode, Result};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::widgets::{ListState, TableState};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub use data::Snapshot;

/// 兜底刷新间隔：唤醒文件没人摸也照样更新
const FALLBACK_REFRESH: Duration = Duration::from_secs(3);
/// 输入轮询间隔：够短，唤醒文件一变就能立刻重画
const POLL: Duration = Duration::from_millis(100);

pub const TAB_OVERVIEW: usize = 0;
pub const TAB_TASKS: usize = 1;
pub const TAB_AGENTS: usize = 2;
pub const TAB_MESSAGES: usize = 3;
pub const TAB_EVENTS: usize = 4;
pub const TAB_DECISIONS: usize = 5;
pub const TAB_PITS: usize = 6;

pub const TABS: [&str; 7] = ["总览", "任务", "队友", "消息", "事件", "决策", "坑板"];

pub struct App {
    db_path: PathBuf,
    pub project_name: String,
    pub tab: usize,
    pub snap: Snapshot,
    pub attention: ListState,
    pub tasks: TableState,
    pub agents: TableState,
    pub threads: TableState,
    pub events: ListState,
    pub decisions: TableState,
    pub pits: TableState,
    /// 事件流跟随最新：置位时新事件一来就顶到最上面
    pub follow: bool,
    pub help: bool,
    pub quit: bool,
    pub last_refresh: Instant,
    /// 上一轮看到的唤醒文件时间戳
    wake_seen: Option<SystemTime>,
}

impl App {
    pub fn new(db_path: PathBuf, project_name: String) -> Result<Self> {
        let snap = data::load(&db_path, &project_name)?;
        let mut app = Self {
            wake_seen: wake_stamp(&db_path),
            db_path,
            project_name,
            tab: TAB_OVERVIEW,
            snap,
            attention: ListState::default(),
            tasks: TableState::default(),
            agents: TableState::default(),
            threads: TableState::default(),
            events: ListState::default(),
            decisions: TableState::default(),
            pits: TableState::default(),
            follow: true,
            help: false,
            quit: false,
            last_refresh: Instant::now(),
        };
        app.clamp_selection();
        Ok(app)
    }

    pub fn reload(&mut self) {
        match data::load(&self.db_path, &self.project_name) {
            Ok(snap) => self.snap = snap,
            // 读失败不退出：留着上一帧的数据，只在顶部报一句
            Err(err) => self.snap.warnings.push(format!("刷新失败：{}", err.message)),
        }
        self.last_refresh = Instant::now();
        self.wake_seen = wake_stamp(&self.db_path);
        if self.follow && self.tab == TAB_EVENTS {
            self.events.select(Some(0));
        }
        self.clamp_selection();
    }

    /// 唤醒文件变了就说明有事件落库
    pub fn wake_changed(&self) -> bool {
        wake_stamp(&self.db_path) != self.wake_seen
    }

    /// 当前页的可选项数。总览看「需要你」，消息页看欠条。
    pub fn len_of(&self, tab: usize) -> usize {
        match tab {
            TAB_OVERVIEW => self.snap.attention.len(),
            TAB_TASKS => self.snap.tasks.len(),
            TAB_AGENTS => self.snap.agents.len(),
            TAB_MESSAGES => self.snap.threads.len(),
            TAB_EVENTS => self.snap.event_lines.len(),
            TAB_DECISIONS => self.snap.decisions.len(),
            TAB_PITS => self.snap.pits.len(),
            _ => 0,
        }
    }

    /// 当前页的选中状态。七个状态类型不同（Table/List），没法塞进一个 `&mut dyn`，
    /// 只能按页分发——好在每处都只是「读索引 / 写索引」两个动作。
    fn selected_of(&self, tab: usize) -> Option<usize> {
        match tab {
            TAB_OVERVIEW => self.attention.selected(),
            TAB_TASKS => self.tasks.selected(),
            TAB_AGENTS => self.agents.selected(),
            TAB_MESSAGES => self.threads.selected(),
            TAB_EVENTS => self.events.selected(),
            TAB_DECISIONS => self.decisions.selected(),
            _ => self.pits.selected(),
        }
    }

    fn select_on(&mut self, tab: usize, index: Option<usize>) {
        match tab {
            TAB_OVERVIEW => self.attention.select(index),
            TAB_TASKS => self.tasks.select(index),
            TAB_AGENTS => self.agents.select(index),
            TAB_MESSAGES => self.threads.select(index),
            TAB_EVENTS => self.events.select(index),
            TAB_DECISIONS => self.decisions.select(index),
            _ => self.pits.select(index),
        }
    }

    fn select_delta(&mut self, delta: isize) {
        let tab = self.tab;
        let len = self.len_of(tab);
        if len == 0 {
            self.select_on(tab, None);
            return;
        }
        let current = self.selected_of(tab).unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, len as isize - 1) as usize;
        self.select_on(tab, Some(next));
    }

    fn select_edge(&mut self, last: bool) {
        let tab = self.tab;
        let len = self.len_of(tab);
        if len == 0 {
            self.select_on(tab, None);
        } else {
            self.select_on(tab, Some(if last { len - 1 } else { 0 }));
        }
    }

    /// 数据重载后把选中项夹回合法范围，删掉的行不会留下越界索引
    fn clamp_selection(&mut self) {
        for tab in 0..TABS.len() {
            let len = self.len_of(tab);
            let next = match self.selected_of(tab) {
                Some(i) if len > 0 => Some(i.min(len - 1)),
                _ => None,
            };
            self.select_on(tab, next);
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        // raw mode 下没有默认的 SIGINT，Ctrl-C 得自己认
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
            self.quit = true;
            return;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.help {
                    self.help = false;
                } else {
                    self.quit = true;
                }
            }
            KeyCode::Char('?') => self.help = !self.help,
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.tab = (self.tab + 1) % TABS.len();
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.tab = (self.tab + TABS.len() - 1) % TABS.len();
            }
            KeyCode::Char(c @ '1'..='7') => self.tab = c as usize - '1' as usize,
            KeyCode::Down | KeyCode::Char('j') => self.select_delta(1),
            KeyCode::Up | KeyCode::Char('k') => self.select_delta(-1),
            KeyCode::PageDown => self.select_delta(10),
            KeyCode::PageUp => self.select_delta(-10),
            KeyCode::Home | KeyCode::Char('g') => self.select_edge(false),
            KeyCode::End | KeyCode::Char('G') => self.select_edge(true),
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('f') => {
                self.follow = !self.follow;
                if self.follow && self.tab == TAB_EVENTS {
                    self.events.select(Some(0));
                }
            }
            _ => {}
        }
    }
}

fn wake_stamp(db_path: &Path) -> Option<SystemTime> {
    std::fs::metadata(db::wake_path(db_path))
        .and_then(|meta| meta.modified())
        .ok()
}

pub fn run(db_path: &Path, project_name: &str) -> Result<()> {
    if !std::io::stdout().is_terminal() {
        return Err(AppError::new(
            ErrorCode::Usage,
            "team tui 要在交互终端里跑；管道或重定向下画不出界面。脚本请用 team task list --format json",
        ));
    }

    // 先把第一帧数据读出来：读不到就按普通命令报错，别进了全屏再闪退
    let mut app = App::new(db_path.to_path_buf(), project_name.to_string())?;

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    // 无论成败都要还原终端，否则用户的 shell 会留在 raw mode 里
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        terminal.draw(|frame| render::draw(frame, app))?;

        if event::poll(POLL)? {
            if let Event::Key(key) = event::read()? {
                app.on_key(key);
            }
        }
        if app.quit {
            return Ok(());
        }
        if app.wake_changed() || app.last_refresh.elapsed() >= FALLBACK_REFRESH {
            app.reload();
        }
    }
}
