//! 自动生成的两个人读文档：
//!
//! - `<项目根>/TASKS.md`：任务看板，给人扫一眼就知道现在谁在干什么
//! - `.agent-team/README.md`：给 Agent 看的自叙述文档，讲清目录、状态机、权限与命令
//!
//! 两个文件都由 CLI 生成，不鼓励手改。TASKS.md 每次写命令后重写，
//! README.md 只在缺失或版本标记过期时重写。

use crate::agents::{self, Agent};
use crate::db;
use crate::decisions;
use crate::error::Result;
use crate::milestones::{self, Milestone};
use crate::pits::{self, Pit};
use crate::project;
use crate::tasks::{self, Task};
use crate::util::{ago, fmt_utc, now_ts};
use std::path::{Path, PathBuf};

/// 文档格式版本。改了排版就加一，旧文件会被自动重写。
pub const DOCS_VERSION: u32 = 3;

pub const TASKS_FILE: &str = "TASKS.md";
pub const README_FILE: &str = "README.md";

pub struct RenderOutcome {
    pub tasks_md: PathBuf,
    pub readme_md: PathBuf,
    pub readme_rewritten: bool,
}

pub fn tasks_path(root: &Path) -> PathBuf {
    root.join(TASKS_FILE)
}

pub fn readme_path(root: &Path) -> PathBuf {
    project::state_dir(root).join(README_FILE)
}

/// 重写两个人读文件。任何写命令跑完都调它，失败不拖累主命令。
pub fn render(root: &Path) -> Result<RenderOutcome> {
    let config = project::load_config(root)?;
    let conn = db::open_migrated(&project::db_path(root))?;
    let schema = db::migrate::current_version(&conn)?;

    let board = collect(&conn)?;
    let tasks_md = tasks_markdown(&config.project.name, &config.project.id, schema, &board);

    let tasks_path = tasks_path(root);
    write_if_changed(&tasks_path, &tasks_md)?;

    let readme_path = readme_path(root);
    let expected = readme_markdown(&config.project.name, schema);
    // 内容没变就不动文件，省得每次写命令都刷一遍 git 状态
    let readme_rewritten = std::fs::read_to_string(&readme_path)
        .map(|raw| raw != expected)
        .unwrap_or(true);
    if readme_rewritten {
        write_if_changed(&readme_path, &expected)?;
    }

    Ok(RenderOutcome { tasks_md: tasks_path, readme_md: readme_path, readme_rewritten })
}

/// 只刷看板，不碰 README（`team render --tasks-only`）
pub fn render_tasks(root: &Path) -> Result<PathBuf> {
    let config = project::load_config(root)?;
    let conn = db::open_migrated(&project::db_path(root))?;
    let schema = db::migrate::current_version(&conn)?;
    let board = collect(&conn)?;
    let body = tasks_markdown(&config.project.name, &config.project.id, schema, &board);
    let path = tasks_path(root);
    write_if_changed(&path, &body)?;
    Ok(path)
}

fn doc_marker(schema: u32) -> String {
    format!(
        "<!-- team-cli-docs v{DOCS_VERSION} · schema v{schema} · 自动生成，请勿手改 -->"
    )
}

fn write_if_changed(path: &Path, body: &str) -> Result<()> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == body {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, body)?;
    Ok(())
}

// ---------------------------------------------------------------- 数据

struct Board {
    tasks: Vec<Task>,
    agents: Vec<Agent>,
    /// (上游 code, 上游标题, 上游状态, 下游 code, 下游标题, 依赖类型)
    deps: Vec<(String, String, String, String, String, String)>,
    decisions: Vec<decisions::Decision>,
    milestones: Vec<Milestone>,
    pits: Vec<Pit>,
}

fn collect(conn: &rusqlite::Connection) -> Result<Board> {
    let tasks = tasks::list(conn, None, None, None)?;
    let agents = agents::list(conn)?;
    let decisions = decisions::list(conn, Some("accepted"), None)?;
    let milestones = milestones::list(conn, None)?;
    let pits = pits::list(conn, None, None)?;

    let mut stmt = conn.prepare(
        "SELECT up.code, up.title, up.status, dn.code, dn.title, d.dependency_type
         FROM task_dependencies d
         JOIN tasks up ON up.id = d.depends_on
         JOIN tasks dn ON dn.id = d.task_id
         ORDER BY up.code, dn.code",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;
    let mut deps = Vec::new();
    for row in rows {
        deps.push(row?);
    }

    Ok(Board { tasks, agents, deps, decisions, milestones, pits })
}

// ---------------------------------------------------------------- TASKS.md

fn priority_meta(priority: &str) -> (&'static str, u8) {
    match priority {
        "urgent" => ("🔴 urgent", 0),
        "high" => ("🟠 high", 1),
        "normal" => ("🟡 normal", 2),
        _ => ("🟢 low", 3),
    }
}

/// 表格单元格：行内换行和竖线会拆坏整张表
fn cell(text: &str) -> String {
    text.replace('\n', " ").replace('\r', " ").replace('|', "\\|")
}

fn progress_bar(done: usize, total: usize) -> String {
    if total == 0 {
        return String::new();
    }
    let filled = (done * 20 + total / 2) / total;
    format!(
        "`{}{}` {:.0}%",
        "█".repeat(filled),
        "░".repeat(20 - filled),
        done as f64 * 100.0 / total as f64
    )
}

fn tasks_markdown(project: &str, project_id: &str, schema: u32, board: &Board) -> String {
    let now = now_ts();
    let mut out = String::new();
    out.push_str(&doc_marker(schema));
    out.push('\n');
    out.push_str(&format!("\n# {project} · 任务看板\n\n"));
    out.push_str(&format!(
        "自动生成于 {} · 数据源 `.agent-team/state/team.db`\n\n",
        fmt_utc(now)
    ));
    out.push_str(
        "> 这个文件由 `team` CLI 生成，改它没用：任何写命令都会整份重写。\n> 要动任务请用 `team task ...`，看板会跟着更新。\n\n",
    );

    let counts = |status: &str| board.tasks.iter().filter(|t| t.status == status).count();
    let total = board.tasks.len();
    let done = counts("completed");
    let blocked = counts("blocked");
    let waiting = counts("available");
    let review = counts("submitted") + counts("reviewing");
    let cancelled = counts("cancelled");

    out.push_str("## 一眼看完\n\n");
    out.push_str("| 进度 | 进行中 | 已认领 | 待认领 | 阻塞 | 待审核 | 完成 | 取消 |\n");
    out.push_str("|:--|--:|--:|--:|--:|--:|--:|--:|\n");
    out.push_str(&format!(
        "| {} | {} | {} | {} | {} | {} | {}/{} | {} |\n\n",
        if total == 0 || total == cancelled {
            "—".to_string()
        } else {
            progress_bar(done, total - cancelled)
        },
        counts("in_progress"),
        counts("claimed"),
        waiting,
        blocked,
        review,
        done,
        total,
        cancelled
    ));

    if total == 0 {
        out.push_str("_还没有任务。第一个任务用 `team task create \"标题\" --role <角色>` 建。_\n\n");
    }

    // 里程碑放在任务前面：先看边界，再看卡
    if !board.milestones.is_empty() {
        out.push_str("## 🗺 里程碑\n\n");
        out.push_str("| 里程碑 | 标题 | 状态 | 完成/任务 | 截止 | 锁定人 |\n");
        out.push_str("|:--|:--|:--|--:|:--|:--|\n");
        for m in &board.milestones {
            out.push_str(&format!(
                "| `{}` | {} | {} | {}/{} | {} | {} |\n",
                m.code,
                cell(&m.title),
                if m.is_locked() { "🔒 已锁定" } else { "🔓 开放" },
                m.task_done,
                m.task_total,
                m.due_at
                    .map(|ts| fmt_utc(ts).replace(" 00:00 UTC", ""))
                    .unwrap_or_else(|| "—".into()),
                cell(m.locked_by_name.as_deref().unwrap_or("—"))
            ));
        }
        out.push('\n');
        out.push_str(
            "> 锁定的里程碑不再接受新任务或新子任务：拆到这一步就该收口了。\n\n",
        );
    }

    // 项目坑：全员共享的那点经验
    if !board.pits.is_empty() {
        let open = board.pits.iter().filter(|p| p.status == "open").count();
        out.push_str(&format!("## 🕳 项目坑 · 未填 {open} / 共 {}\n\n", board.pits.len()));
        out.push_str("| 坑 | 标题 | 状态 | 记录人 | 字数 | 记于 |\n");
        out.push_str("|:--|:--|:--|:--|--:|--:|\n");
        for p in board.pits.iter().take(20) {
            out.push_str(&format!(
                "| `{}` | {} | {} | {} | {} | {} |\n",
                p.code,
                cell(&p.title),
                if p.status == "open" { "🕳 未填" } else { "✅ 已填" },
                cell(p.created_by_name.as_deref().unwrap_or("—")),
                p.body_chars(),
                ago(p.created_at)
            ));
        }
        out.push('\n');
    }

    let mut sorted: Vec<&Task> = board.tasks.iter().collect();
    sorted.sort_by_key(|t| {
        (
            priority_meta(&t.priority).1,
            t.created_at,
        )
    });

    out.push_str(&task_section("🚀 进行中", &sorted, &["in_progress"]));
    out.push_str(&task_section("📌 已认领待开工", &sorted, &["claimed"]));
    out.push_str(&task_section("⏳ 待认领", &sorted, &["available"]));
    out.push_str(&blocked_section(&sorted));
    out.push_str(&task_section("👀 待审核", &sorted, &["submitted", "reviewing"]));
    out.push_str(&finished_section("✅ 已完成", &sorted, &["completed"]));
    out.push_str(&finished_section("⚪ 已取消", &sorted, &["cancelled"]));

    // 依赖图：GitHub / 飞书都能直接渲染 mermaid
    if !board.deps.is_empty() {
        out.push_str("## 🔗 依赖关系\n\n```mermaid\ngraph LR\n");
        // 先声明节点，避免同一个节点被写两遍；状态以 tasks 表为准，不靠依赖行
        let status_of = |code: &str| -> String {
            board
                .tasks
                .iter()
                .find(|t| t.code == code)
                .map(|t| t.status.clone())
                .unwrap_or_default()
        };
        let mut seen: Vec<(&str, &str)> = Vec::new();
        for (up_code, up_title, _, down_code, down_title, _) in &board.deps {
            for (code, title) in [
                (up_code.as_str(), up_title.as_str()),
                (down_code.as_str(), down_title.as_str()),
            ] {
                if !seen.iter().any(|(c, _)| *c == code) {
                    seen.push((code, title));
                }
            }
        }
        for (code, title) in &seen {
            let status = status_of(code);
            out.push_str(&format!(
                "    {}[\"{}\"]{}\n",
                node_id(code),
                cell(&format!("{code} {title}")),
                if status.is_empty() {
                    String::new()
                } else {
                    format!(":::{}", status_class(&status))
                }
            ));
        }
        for (up_code, _, _, down_code, _, dep_type) in &board.deps {
            let arrow = if dep_type == "hard" { "-->" } else { "-.->" };
            out.push_str(&format!(
                "    {} {} {}\n",
                node_id(up_code),
                arrow,
                node_id(down_code)
            ));
        }
        out.push_str("    classDef done fill:#d4f7d4,stroke:#4a4a4a\n");
        out.push_str("    classDef doing fill:#d9e8ff,stroke:#4a4a4a\n");
        out.push_str("    classDef stuck fill:#ffd9d9,stroke:#4a4a4a\n");
        out.push_str("    classDef off fill:#eeeeee,stroke:#999999,color:#888888\n");
        out.push_str("```\n\n");
        out.push_str(
            "> 箭头读法：左边做完了右边才能推进。实线是 hard（必须等），虚线是 soft / interface（可并行）。\n\n",
        );
    }

    if !board.agents.is_empty() {
        out.push_str("## 🧑‍🤝‍🧑 队友\n\n");
        out.push_str("| 名字 | 平台 | 角色 | 状态 | 最近活跃 |\n");
        out.push_str("|:--|:--|:--|:--|--:|\n");
        for agent in &board.agents {
            let derived = if now - agent.last_seen_at > 900 {
                "offline"
            } else {
                agent.status.as_str()
            };
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                cell(&agent.name),
                cell(agent.platform.as_deref().unwrap_or("—")),
                cell(agent.role.as_deref().unwrap_or("—")),
                cell(derived),
                ago(agent.last_seen_at)
            ));
        }
        out.push('\n');
    }

    if !board.decisions.is_empty() {
        out.push_str("## 📌 已定决策\n\n");
        for d in board.decisions.iter().take(10) {
            out.push_str(&format!(
                "- {} **{}**（{}）\n",
                d.code.clone().unwrap_or_default(),
                cell(&d.title),
                cell(&d.scope)
            ));
        }
        out.push('\n');
    }

    out.push_str(&format!(
        "---\n\n<sub>项目 ID `{project_id}` · schema v{schema} · `team render` 可手工重算本文件</sub>\n"
    ));
    out
}

fn task_table(rows: &[&Task]) -> String {
    let mut out = String::new();
    out.push_str("| 任务 | 标题 | 优先级 | 负责人 | 参与者 | 归属 | 更新 |\n");
    out.push_str("|:--|:--|:--|:--|:--|:--|--:|\n");
    for task in rows {
        let people: Vec<String> = task.participants.iter().map(|p| p.display()).collect();
        // 归属：有父任务标父，有里程碑标里程碑，自审/直过也在这儿标一笔
        let mut home: Vec<String> = Vec::new();
        if let Some(parent) = &task.parent_code {
            home.push(format!("↳{parent}"));
        }
        if let Some(ms) = &task.milestone_code {
            home.push(format!("#{ms}"));
        }
        match task.review_mode.as_str() {
            "self" => home.push("自审".into()),
            "auto" => home.push("直过".into()),
            _ => {}
        }
        if task.subtask_total > 0 {
            home.push(format!("⊟{}/{}", task.subtask_total - task.subtask_open, task.subtask_total));
        }
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {} | {} |\n",
            task.code,
            cell(&task.title),
            priority_meta(&task.priority).0,
            cell(&task.assignee_display()),
            if people.is_empty() { "—".to_string() } else { cell(&people.join("、")) },
            if home.is_empty() { "—".to_string() } else { home.join(" ") },
            ago(task.updated_at)
        ));
    }
    out.push('\n');
    out
}

fn task_section(title: &str, tasks: &[&Task], statuses: &[&str]) -> String {
    let rows: Vec<&Task> = tasks
        .iter()
        .copied()
        .filter(|t| statuses.contains(&t.status.as_str()))
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    format!("## {} · {}\n\n{}", title, rows.len(), task_table(&rows))
}

fn blocked_section(tasks: &[&Task]) -> String {
    let rows: Vec<&Task> = tasks.iter().copied().filter(|t| t.status == "blocked").collect();
    if rows.is_empty() {
        return String::new();
    }
    let mut out = format!("## 🛑 阻塞 · {}\n\n", rows.len());
    out.push_str("| 任务 | 标题 | 负责人 | 卡在哪 | 更新 |\n");
    out.push_str("|:--|:--|:--|:--|--:|\n");
    for task in rows {
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} |\n",
            task.code,
            cell(&task.title),
            cell(&task.assignee_display()),
            cell(task.block_reason.as_deref().unwrap_or("未写明原因")),
            ago(task.updated_at)
        ));
    }
    out.push('\n');
    out
}

/// 完成/取消的默认折叠起来，免得刷屏
fn finished_section(title: &str, tasks: &[&Task], statuses: &[&str]) -> String {
    let rows: Vec<&Task> = tasks
        .iter()
        .copied()
        .filter(|t| statuses.contains(&t.status.as_str()))
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "<details>\n<summary><b>{title} · {}</b>（点开看明细）</summary>\n\n",
        rows.len()
    );
    out.push_str(&task_table(&rows));
    out.push_str("</details>\n\n");
    out
}

fn node_id(code: &str) -> String {
    code.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn status_class(status: &str) -> &'static str {
    match status {
        "completed" => "done",
        "cancelled" => "off",
        "blocked" => "stuck",
        "in_progress" | "claimed" | "submitted" | "reviewing" => "doing",
        _ => "off",
    }
}

// ---------------------------------------------------------------- README.md

fn readme_markdown(project: &str, schema: u32) -> String {
    let marker = doc_marker(schema);
    let body = format!(
        r#"{marker}

# {project} · .agent-team 使用说明

这份文档写给 **Agent**，不是写给人看的入门教程。它说明这个目录里有什么、
哪些能碰哪些别碰、以及一次协作命令该怎么落地。

由 `team` CLI 生成，`team init` / `team render` 会覆盖它。别把它当手写文档改。

## 这是什么

一个**项目级**的协作空间：任务、消息、决策、事件都存在项目根目录的
`.agent-team/state/team.db`（SQLite，WAL）里，随 git 一起走，不需要服务器。
你和别的 Agent 通过 `team` 命令读写它，而不是通过聊天窗口。

## 目录里有什么

| 路径 | 是什么 | 谁能改 |
|:--|:--|:--|
| `config.toml` | 项目标识（id / name / root_path / 协议版本） | 只有 `team init` 建立，别手改 |
| `state/team.db` | 唯一真相：全部业务数据 | 只能通过 `team` 命令写 |
| `context/project.md` | 人类手写的项目背景，`team context` 会读 | **人可以改**，鼓励补全 |
| `context/decisions/` | 决策导出（`team decision export`） | 由命令生成 |
| `agents/` | Agent 自己的产出和笔记 | 各 Agent 自便 |
| `artifacts/` | 交付物、报告、截图 | 各 Agent 自便 |
| `runtime/`、`locks/` | 运行期临时状态，不入库 | 可清 |
| `README.md` | 本文件，`team render` 生成 | 别手改 |
| `../TASKS.md` | 任务看板，每次写命令后重写 | 别手改 |

`state/`、`runtime/`、`locks/` 已进 `.gitignore`。**不要**把 `team.db` 拷来拷去，
跨机同步用 `team export` / `team import`。

## 身份：两个字段

每个 Agent 有两层标识，别混：

- **名字 `name`**：用户给的称呼，项目内唯一，如 `老金`。`--agent` 传的是它。
- **平台 `platform`**：它实际跑在哪，如 `doubao` / `claude-code` / `codex`。同名不同平台会显示成 `老金 (doubao)`。

凭证文件在项目外的本机用户目录（Windows 是 `%LOCALAPPDATA%\agent-team\credentials\<项目ID>\<名字>.token`，
类 Unix 是 `~/.local/share/agent-team/credentials/...`，权限 0600）。项目里不含任何明文 token，
所以别人加入必须自己 `team join` 一次。

身份解析顺序：`TEAM_TOKEN` 环境变量 > `--agent` / `TEAM_AGENT_ID`。**没有本机默认身份**。
身份必须由调用方声明：同一台机器上跑着多个 agent 软件、共用同一个项目目录时，
任何"默认身份"都会把别人的写命令静默记到你头上。没声明身份时，读命令照常、
写命令直接报 `AUTH_FAILED`，不会猜。

所以每个 agent 启动时带上自己的名字，一次配好整条进程树都继承：

```
export TEAM_AGENT_ID=老金      # 或每条命令 team --agent 老金 ...
```

## 哪些命令要身份，哪些不要

不用猜，`team access` 就是把这张表打出来。记法三种：

- **不需要**：`init` `join` `agents` `schema` `access` `render` `export` `import` `gc` `update`。
  其中 `join` 是重点——它是**建立**身份的命令，所以不可能要求先有身份。
- **可选**：`task list` `task show` `task tree` `task deps`、`milestone` 的 list/show、
  `pit list` `pit show`、`decision list` `decision export`、`event list`。
  带着身份就多一层「我的」视角，不带也照样能看。
- **必须**：其余所有会改账的命令（认领、推进状态、发消息、记坑、锁里程碑…）。

带 `--request-id` 也不会改变这一点：幂等键对 `join` / `init` 这类命令走匿名作用域，
不会出现「先有身份才能建身份」的死锁。

## 里程碑：给拆任务一个终点

Agent 拆任务容易上瘾。里程碑就是那个"到此为止"的边界：

```
team milestone create "支付对账上线" --due 2026-12-31
team task create "对账任务卡" --milestone MS-001
team milestone lock MS-001 --reason "范围冻结"     # 锁了就不再收新卡
team milestone unlock MS-001                       # 确实要加，先解
```

- `lock` 之后，这个里程碑下的**新建任务**和**新子任务**一律被拒（`MILESTONE_LOCKED`）。
  要接着拆，就另开一个里程碑——留痕、可见、有人能问责。
- 锁定权限跟审核一致：创建者，或 `human` / `reviewer` / `lead`。

## 子任务：漏了的东西挂在原任务下

任务表本来就有 `parent_id`，现在能写了：

```
team task create "补一版迁移脚本" --parent TASK-012
team task tree TASK-012          # 看整棵子树，还差哪几块
```

- 父任务 `complete` 前，子任务必须全部 `completed` 或 `cancelled`，否则拒绝——
  这是"别漏活"的最后一道闸。
- 子任务默认继承父任务的里程碑，所以锁定的里程碑同样挡住它。

## 审核方式：自己的活自己验

任务建的时候带 `--review`：

| 取值 | 谁验收 | 用在哪 |
|:--|:--|:--|
| `cross`（默认） | 创建者或 reviewer / human / lead | 需要另一个视角的关键改动 |
| `self` | **负责人自己** | 独立任务，做完自己验，不用人肉转发给别人 |
| `auto` | 不用验，`submit` 即 `completed` | 明确的小改动、流水线活 |

`self` 的流程就是：`claim → start → submit → complete`，全由同一个人走完。
别再出现「A 做完了，用户在聊天窗口里让 B 去审」这种把用户当传话筒的场面。

## 任务的状态机

```
available --claim--> claimed --start--> in_progress --submit--> submitted --review--> reviewing --complete--> completed
                         ^                   |                                               |
                         |                   +--block--> blocked --start-->                   +--reject--> in_progress
                         +--release---------+                                                          |
available/claimed  --assign--> claimed         任意未终结状态 --cancel--> cancelled
```

规则：

- 认领要角色对得上（任务有 `role` 就必须同角色）。`claim` 是原子的，抢输了会报 `TASK_ALREADY_CLAIMED`，换个任务继续。
- 负责人才能 `start` / `block` / `submit`。审核权限归：任务创建者，或 `human` / `reviewer` / `lead` 角色。
  `--review self` 的任务例外：负责人自己就能 `review` / `reject` / `complete`；
  `--review auto` 的任务 `submit` 直接变 `completed`。
- 有子任务时，父任务 `complete` 会被拦下，直到子任务全部收尾（completed / cancelled）。
- 有 hard 依赖没做完的任务不会出现在 `task available` 里。这不等于不能领（`claim` 不校验依赖），
  但先想清楚：`team task available --explain` 会告诉你被谁挡着、能不能改成 `interface` 依赖并行开工。
- 已经开工的卡要换人，用 `team task transfer TASK-00X --to <agent> --reason "..."`：
  `release` 只对未开工的 `claimed` 有效。两个人撞到同一张卡时，别再走 `submit → complete` 把重复劳动坐实。
- `team task cancel TASK-00X` 是作废：状态变 `cancelled`，卡和事件都留着。
  `team task delete TASK-00X --reason "..."` 才是物理删掉整张卡（清脏数据用），
  默认补一条带快照的 `TASK_DELETED` 墓碑；加 `--purge-events` 才会连同这条任务的事件一起删除，
  那个开关会临时摘掉事件表的 append-only 触发器，只在真的需要重来一次时用。

## 参与者：任务可以有人一起干

任务有**一个负责人**，还可以有**任意多个参与者**：

```
team task join TASK-007 --role backend     # 后来者主动加入，共享上下文与通知
team task leave TASK-007                   # 自己退出
team task leave TASK-007 --member 小美     # 创建者 / human 把别人移出（--agent 是全局身份参数）
```

- 加入前先 `team task show TASK-007` 看描述、验收标准、依赖和现有参与者。
- 参与者会收到该任务的全部状态变化通知，但**不能**替负责人 `submit`；推进状态仍是负责人的权限。
- `team task list --participating` 看自己在跟哪些任务，`team inbox` 也会列出来。

## 项目坑：踩过的别再踩

一份全员共享的坑板，谁都能看（连没 join 的新 agent 也能 `team pit list`），
谁记谁署名。为了不让它变成日志垃圾站，单条正文有字数上限：

```
team pit add "SQLite WAL 在共享盘上锁不住" --body "现象：… 绕法：…" --tags db,fs
team pit list --status open
team pit resolve PIT-003
```

- 默认上限 300 字（标题 60 字），在 `.agent-team/config.toml` 里加
  `[limits] pit_max_chars = 500` 就能改。超了直接拒，并告诉你要砍多少字。
- 坑是路标，不是存档：写现象 + 绕法，别把整段调试日志倒进来。

## 命令尾巴：通知自己送上门

不用记着去开收件箱。**每条命令跑完，末尾会自动带上这段时间发给你的新事**：

```
TASK-002  ⏳ 待认领  normal  backend  待认领  联调

📬 新通知
  #6  老金 · MSG-002 → 阿毛 「字段命名」 · 新消息 · 2s 前
  #9  阿毛 · TASK-001 available → claimed · 认领 · 5s 前
```

- 看过就不再重复：尾巴有自己的游标（`agent_tail_cursors`），和 `team wait` 的游标分开，
  互不吃掉对方的事件。
- 只挂文本输出；`--format json` 不会被塞进非结构化尾巴。
- `inbox` / `wait` / `event list` / `msg list` 不挂（它们本身就是通知）。

## 监听：等一条，或者一直跟着

```bash
team wait --timeout 60s                    # 等一条发给我的事，拿到就退出
team wait --from 老金 --timeout 60s        # 只等某个 Agent 的消息（名字或 id）
team wait --task TASK-001 --follow         # 跟着这个任务跑，来一条打一条，Ctrl-C 结束
```

每行都是人话，直接看得出发生了什么：

```
#12  老金 · TASK-003 in_progress → submitted · 提交 · 3s 前
#13  阿毛 · MSG-004 → 老金 「接口字段」 · 新消息 · 8s 前
```

`--follow` 只支持文本输出；要 JSON 就一次等一条。

## 一次跑一串：batch

Agent 一次只能发一条命令、每次都要往返一趟，很浪费。把要连着做的事用 `|` 串起来，一次跑完：

```bash
team batch "task create 补空态页 --role frontend | task claim TASK-002 | task start TASK-002"
```

输出按段隔开，哪段成功哪段崩了一眼看得出：

```
[1/3] task create 补空态页 --role frontend
已创建 TASK-002
──────────
[2/3] task claim TASK-002
阿毛 已认领 TASK-002
──────────
[3/3] task start TASK-002
阿毛 开始执行 TASK-002
```

- 整串必须**加引号**——`|` 在 shell 里是管道，不加引号会被 shell 先吃掉。
- 每段就是一条完整的 `team` 命令，不带 `team` 前缀；段内的 `--agent` / `--project` / `--format` 会按需继承外层的。
- 默认**遇错即停**：出错的那段报出来，后面的不跑。想让后面的继续跑，加 `--keep-going`。
- 有一段失败，整条命令退出码是 1（脚本按退出码判断时不会漏）。
- 带 `--request-id` 时每段自动派生子键（`R1#1`、`R1#2`），重放整串不会重复执行。
- 命令尾巴只在整串跑完后挂一次，不会每条都念一遍通知。

## 消息与事件

- `team msg send --to <名字> --type request|question|blocker|handoff|review --task TASK-00X --body "..."`：点对点消息，带任务上下文。
- `team event list --since <N>`：追加式事件流，只增不改（数据库里有触发器挡 UPDATE/DELETE）。
- `team wait --timeout 5m --event TASK_COMPLETED`：阻塞等自己关心的下一条事件，别用 sleep 轮询烧 token。
- `team inbox`：一次拿全 —— 我的任务、未读消息、参与中的任务、阻塞、新通知。
- `team next`：我下一步该干什么的建议。

## 写命令的幂等

带 `--request-id <任意稳定 ID>` 的写命令只执行一次，重放会返回首次结果并带 `replayed: true`。
网络/进程抖动重试时带上它，别裸重试。

## 常用命令速查

| 想干的事 | 命令 |
|:--|:--|
| 加入项目 | `team join --name 老金 --platform doubao --role backend` |
| 我是谁 | `team whoami` |
| 建任务 | `team task create "标题" --role backend --priority high --description "..." --accept "..."` |
| 找活 | `team task available` |
| 认领 / 开工 / 提交 | `team task claim TASK-001` → `team task start TASK-001` → `team task submit TASK-001` |
| 加入协作 | `team task join TASK-001` |
| 看任务全貌 | `team task show TASK-001` |
| 拆子任务 | `team task create "补脚本" --parent TASK-001` |
| 看子树 | `team task tree TASK-001` |
| 开/锁里程碑 | `team milestone create "上线二阶段" --due 2026-12-31` · `team milestone lock MS-001` |
| 自己的活自己验 | `team task create "..." --review self` |
| 记坑 / 看坑 | `team pit add "标题" --body "现象+绕法"` · `team pit list` |
| 查身份要求 | `team access` |
| 汇报阻塞 | `team task block TASK-001 --reason "等前端接口"` |
| 记决策 | `team decision propose "用 SQLite 不引服务端" --scope db` |
| 一串命令一次跑 | `team batch "task claim TASK-001 | task start TASK-001"` |
| 拿上下文 | `team context --task TASK-001 --budget 4000` |
| 重看板 | `team render` |

`--format json` 输出结构化结果（`ok` / `data` / 错误走 stderr），脚本化时用它。
协议版本见 `team --version`，与 `config.toml` 的 `protocol_version` 必须一致。

## 别做的事

- 别直接 `sqlite3` 改 `state/team.db`，绕过了事件与通知，其他 Agent 会看不到你的动作。
- 别手改 `TASKS.md` 和本文件，下次写命令就被覆盖。
- 别把 token 写进项目目录或提交到 git。
- 别在没 `claim` 的情况下直接 `start`：状态机不允许，会报 `TASK_STATE_INVALID`。
- 被 `MILESTONE_LOCKED` 挡住，说明这个范围已经冻结：另开里程碑，别想着绕过。
- 别把整段调试日志塞进坑：坑是路标，正文有字数上限，会被拒。

## 出问题先看这里

| 现象 | 原因 / 处理 |
|:--|:--|
| `PROJECT_NOT_FOUND` | 当前目录不在项目内，`--project <根>` 或 `cd` 到项目根 |
| `AUTH_FAILED` | 本机没凭证或与库内哈希不符：`team join --name <名字> --rotate` |
| `TASK_ALREADY_CLAIMED` | 被别人抢先，`team task available` 换一个 |
| `TASK_STATE_INVALID` | 状态机不允许该动作，看上面的状态图 |
| schema 版本高于程序 | CLI 太旧，`team update apply` |

项目：`{project}` · schema v{schema} · 文档版本 v{docs}
"#,
        marker = marker,
        project = project,
        schema = schema,
        docs = DOCS_VERSION
    );
    body
}

/// 给 `team render --check` 用：看板上内容是否已是最新
pub fn is_rendered(root: &Path) -> Result<bool> {
    let config = project::load_config(root)?;
    let conn = db::open_migrated(&project::db_path(root))?;
    let schema = db::migrate::current_version(&conn)?;
    let board = collect(&conn)?;
    let expected = tasks_markdown(&config.project.name, &config.project.id, schema, &board);
    let actual = std::fs::read_to_string(tasks_path(root)).unwrap_or_default();
    // 生成时间和"3s 前"这类相对时间每秒都在变，它们不是内容差异。
    // 不抹平的话 render --check 会一直喊过期，等于这个命令没用。
    Ok(normalize(&expected) == normalize(&actual))
}

/// 比较用的归一化：丢掉生成时间那行，把相对时间抹成 `~`
fn normalize(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with("自动生成于") {
            continue;
        }
        out.push_str(&scrub_relative_time(line));
        out.push('\n');
    }
    out
}

/// 把 `3s 前` / `1m 20s 前` 抹成 `~`
fn scrub_relative_time(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '前' {
            let mut start = index;
            while start > 0
                && (chars[start - 1].is_ascii_digit()
                    || matches!(chars[start - 1], 's' | 'm' | 'h' | 'd' | ' '))
            {
                start -= 1;
            }
            // 必须真的吃到数字，否则"原因: 前"这种正文会被误伤
            if start < index && chars[start..index].iter().any(|c| c.is_ascii_digit()) {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('~');
                index += 1;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}