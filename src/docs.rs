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
pub const DOCS_VERSION: u32 = 13;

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
            // 状态列和 `team agents` 同源：意愿（off）> 观测（offline）> 自报
            let derived = agent.status_label(now);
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

## 进来先看这一屏

```bash
team board          # 加 --format json 给 agent 解析
```

输出五段：主理人是谁、当前目标与验收、`进行中 / 可领 / 阻塞 / 待验收` 计数、
异常（租约过期、长时间阻塞、互等、互锁告警）、待定性备注。一屏看完再决定干什么。

- `team board` 只读，不拦人、不需要身份。它是「项目现在什么样」，
  不是「你该干什么」——后者自己从可领列表里挑。
- 异常那一段是给人看的：租约过期跑 `team tick`，互等要人拍板，长时间阻塞
  要么改派要么拆卡，互锁告警（`⚠ 互锁 …`）找主理人裁决。工具能做的只是把「没人喊但确实卡着」的事摆到明面上。
- Agent 每次上场先跑这一屏，比先翻十个命令快得多。

## 开工第一件事：判断现在是哪种协作模式

同一份项目数据可能被三种方式使用。规则不一样，**判错的代价也不对称**：

| 模式 | 场景 | 你必须假设 |
|:--|:--|:--|
| **并发** | 多个 Agent 同时在这个项目上跑 | 任何共享资源都可能被别人同时碰 |
| **接力** | 上一个 Agent 跑完了，用户让你接手 | 状态在库里，不在聊天记录里 |
| **单人** | 只有你一个，用户直接对你派活 | 没有别人，但状态照样要留痕 |

判错的方向决定代价：**并发环境按单人跑，会覆盖别人的活**；单人环境按并发跑，
只是多几次 `claim`、多发两条消息。所以：

> **不确定有没有别人在跑，就当他有。**

### 怎么判：先问工具，再自己看

第一件事永远是这一条：

```bash
team mode      # 打印锁定值、生效值、判据
```

输出长这样：

```
模式: auto（自动，现算）
生效: concurrent（并发）
判据: 老金 45s 前还在动；TASK-003 由老金进行中
影响: 新任务默认 --review cross；不阻止任何命令，随时可以再加 Agent
```

`auto` 时判据来自三处：`team agents` 里除你之外 `last_seen` 在 900 秒内**且没有下班**
的人、`tasks` 里别人名下的 `claimed` / `in_progress` 卡、有没有待处理的 `handoff` 消息。
用户明确交代过就锁定，不再现算：

```bash
team mode set solo --reason "这轮只有我"
team mode set concurrent --reason "三个人一起上"
team mode set auto                      # 交回给现算
```

改成原来的值不会写事件（事件表只增不删，空转记录是永久噪音）。
任何有身份的 Agent 都能改，改动进事件流 `PROJECT_MODE_CHANGED`，谁改的、为什么，一眼可见。

**模式是软约束，不拦任何命令。** 它只改两件事：`task create` 不给 `--review` 时的默认值
（单人 → `self`，其余 → `cross`），以及 `team inbox` / `team mode` 里的一句提示。
用户随时能在 solo 的项目里再拉一个 Agent 进来——所以「模式对不对」最终还是你判断。

用户的话和库里观测冲突时，**以用户为准**，然后 `team mode set` 把它记下来：

| 用户的话 | 判定 |
|:--|:--|
| "一起 / 同时 / 并行 / 两个窗口 / 你也叫上 X / 让 X 一起看看" | concurrent |
| "等 X 做完你再来 / 接手 X 的 / 接着 X 干" | sequential |
| 只跟你一个人说话、直接派活、没有别人出现过 | solo |

判断靠 `team agents` 的 `last_seen`，不要靠 `team event list --since 0`：它按序号
**从旧到新**返回，`--limit 20` 给的是最早那 20 条，不是最近那 20 条。

**在首条回复里用一句话声明生效模式和判据**，例如「按并发模式执行，库存里还有老金在跑」。
声明不是形式主义：判错了用户一眼能看出来并纠正你；不声明，错就一直错到出事。

`offline` 是推导值，不是死亡判定。显示 offline 只说明它 900 秒没执行命令，
不代表它不会回来。它没做完的卡，按「可能回来」处理。

### 并发模式（多人同时跑）

| # | 规则 |
|:--|:--|
| **A1** | 每条命令带身份：`--agent <名字>` 或 `TEAM_AGENT_ID`。**不用默认身份**——同机多开时，它会把别人的写命令记到你头上。 |
| **A2** | 动手前先 `claim`。抢输了报 `TASK_ALREADY_CLAIMED`，换一张，别对同一张反复重试。 |
| **A3** | 一个文件同一时间只有一个负责人。改共享文件前 `team task show` 看有没有人声明在同一区域；有就 `msg send --type question` 把边界问清，**等回复再动**。 |
| **A4** | 做完立刻 `submit`，并用 `msg send --type handoff` 把交接信息给下游。别让用户当传话筒。 |
| **A5** | 卡住立刻 `task block --reason`，不要静默停着。等外部输入用 `team wait --timeout`，不要 `sleep` 轮询烧 token。 |
| **A6** | 结论进库：`decision propose` / `pit add`。只在聊天窗口说过的结论，对别人等于没发生。 |
| **A7** | 不要并发 `team render`，不要手改 `TASKS.md`。看板由写命令重写，提交前统一 `team render` 一次。 |
| **A8** | 慢命令（`update apply` / `import` / `batch`）重试必须带**同一个** `--request-id`，否则会跑第二遍。 |

一分钟版本：

```bash
team inbox                                # 先看有没有人找我
team task available                       # 找能领的
team task claim TASK-003                  # 原子抢，抢到才算我的
team task start TASK-003
# ……干活，中间可以 team wait 等对方接口……
team task submit TASK-003
team msg send --to 老金 --type handoff --task TASK-003 --body "改了 auth.rs 三处；下一步接 refresh token"
```

### 接力模式（A 完了 B 接）

**接手第一件事不是写代码，是读状态。**顺序固定：

```bash
team inbox                    # 有没有留给我的消息，尤其 --type handoff
team next                     # 建议的下一步
team task show TASK-003       # 描述、验收、依赖、参与者、近期事件
team decision list            # 已经定过的事，别推翻第二遍
team pit list --status open   # 别人踩过的坑
```

| # | 规则 |
|:--|:--|
| **B1** | 禁止问用户「我该干什么」。`inbox` / `next` / `task show` 查完了再问。 |
| **B2** | 交接消息四件事齐全才算交接：**做到哪、下一步、未决问题、坑**。缺一项就是留了个雷。 |
| **B3** | 上游的卡还没 `submit`，不要接管它的 `in_progress`。要么等，要么 `task transfer --reason` 写明原因。 |
| **B4** | 不静默推翻上游结论。要改就新提一条 `decision`，写明取代哪条。 |
| **B5** | 会话结束前必须收尾：没开工的 `release`，开工了的 `block --reason`。不留 `in_progress` 僵尸卡——下一个人会以为你还在干。 |

### 单人模式（只有你）

| # | 规则 |
|:--|:--|
| **C1** | `claim → start → submit` 一步不少。状态机不为单人开后门，跳过会报 `TASK_STATE_INVALID`。 |
| **C2** | 建卡时给 `--review self` 或 `auto`。solo 生效时 `task create` 已经默认 `self`，但显式写出来更稳——模式变了不会回头改已有的卡。别给自己建需要别人验收的卡，然后卡在 `submitted` 上等一个不存在的人。 |
| **C3** | 不用给自己发消息、不用 `wait` 自己。但 `decision` 和 `pit` **照记**——那是写给三个月后的自己看的。 |
| **C4** | 收尾留一段能交接的摘要（任务描述里补一段，或写进 `agents/<名字>/NOTES.md`）。哪天加了人，这几行省一小时。 |

### 模式会变，规则跟着变

- **单人 → 并发**（用户开了第二个窗口，或 `team agents` 出现别人）：立刻补上 A1、A3。
  已持有的卡继续持有，但发一条 `msg` 声明自己在改哪些文件。
- **并发 → 单人**（别人 900 秒没动作）：**不因此获得接管权**。先 `msg` 问，
  无人应答就 `task block --reason "等待 X 无响应"`，或者直接把选择交给用户。
- **接力 → 并发**（一张卡上出现两个人）：先用 `msg` 把边界定死，再各自 `claim` 自己的卡；
  同一张卡不要让两个人同时 `start`。
- 模式是**行为约束**，不是数据状态：切换不重置游标、不重置任务状态。

> 模式不拦你，规则得你自己守。`team mode` 只回答「现在大概是什么情形」，
> 剩下的 A/B/C 靠执行。判据变了（有人加入、有人退出）就重跑一次，别拿开工时的判断
> 干到收工。

### 上下班：声明「现在不接活」

`off` 和 `offline` 是两件事：

| | 含义 | 谁决定 | 会不会自己变 |
|:--|:--|:--|:--|
| `offline` | 900 秒没执行过命令 | 工具按 `last_seen` 推导 | 会，跑一条命令就没了 |
| `off` | 这个人说了「现在不接活」 | 他自己声明 | 不会，只有 `team on` 能改 |

所以**下班的人可能窗口还开着、`last_seen` 是 10 秒前**，看板上照样是 `off`。
这是意愿，不是观测。

```bash
team off --reason "今天收工，明天上午来"    # 下班：名字和身份都留着，只是不接活
team on                                    # 上班：撤掉标记，继续接活
```

下班之后：

- 别人 `task assign` 到你身上会被拒绝，错误码 `AGENT_OFF_DUTY`；真要派得加 `--force`，
  卡会挂在你名下等到你上班。
- 消息照发、通知照记，只是发件人会看到一句「他下班了，消息会留着」——别指望你立刻回。
- `team mode` 现算时**不再把你算作「还在动」**。只有你一个人在岗，就是 solo。
- 但你名下没交的卡仍然算并发证据，判据里会写成「TASK-003 由 老金 进行中（已下班，卡没交）」。
  那些文件可能停在半路，接手的人得先看交接。

| # | 规则 |
|:--|:--|
| **D1** | **只在用户明确说了「先下班 / 别干了 / 这段时间不用你」时才 `off`**。不要自己判断「我没活就下班」——用户以为你还在，结果没人接活。 |
| **D2** | 下班前先收尾：没开工的 `release`，开工的 `submit` 或 `block --reason`，交接信息用 `msg send --type handoff` 留下。`off` 不清理卡片，它只是关掉「派活」这个入口。 |
| **D3** | 不派活给 `off` 的人。确实要派（「他明天来干」）就 `--force`，并在消息里说明是留给他的。 |
| **D4** | `off` 不是离职：身份、历史、卡、消息全在，`team on` 一句话回来。回来时输出会告诉你名下还有几张没交的卡。 |
| **D5** | 自己 `off` 了还干活，`claim` / `start` / `inbox` 都会提醒你——状态和事实不一致时，改状态，别瞒着。 |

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
  `pit list` `pit show`、`decision list` `decision export`、`event list`、
  `focus` `steward`（看目标和主理人，公开）。
  带着身份就多一层「我的」视角，不带也照样能看。
- **必须**：其余所有会改账的命令（认领、推进状态、发消息、记坑、锁里程碑…）。

带 `--request-id` 也不会改变这一点：幂等键对 `join` / `init` 这类命令走匿名作用域，
不会出现「先有身份才能建身份」的死锁。

## 项目主理人：任务图只有一个编排者

Agent 互相派活时，任务图的「边」谁都能画。A 等 B 的产物、B 又在等 A 的产物，
两边都在"努力"，谁也没报错，就那么耗着。加聊天、加催促治不好——只能给图收一个编排者。

**主理人不是门卫。** 三条通道照旧：

- 用户 ↔ 干活的人：直连，说具体要改什么，不必先过主理人
- 用户 ↔ 主理人：问进度、定方向、换目标
- Agent ↔ Agent：照旧互派任务，没有新增审批

主理人只做三件事：**定当前目标、编排任务（改派 / 拆合 / 优先级）、断死锁**。
它不写代码、不审代码、不拦消息。

```bash
team steward take                                   # 第一任由 human 任命
team steward                                        # 现在是谁、目标是什么
team steward transfer --to 阿毛 --reason "分工调整"
```

规则：

- 主理人是**项目级唯一身份**，存在库里（`projects.steward_agent_id`），不是角色名。
  角色是自由字符串，谁都能给自己写上 `steward`；一个 id 只能指一个人。
- 第一任由 `human` 任命；已有主理人时，只有 `human` 能顶替，且必须说明原因——
  换人这件事要能被追问。
- `human` 是用户的代理，换人不等于交权：目标它随时能改回来。
- Agent 自封不了。能自封的编排权等于没有编排权。

### 当前目标：一次只推进一件事

```bash
team focus set "登录页改版" --accept "灰度 10% 无报错"
team focus            # 现在在干什么、怎么算完
team focus clear
```

- 目标一句话（≤80 字）+ 验收一句话（≤160 字）。再长就不是目标，是文档。
- 只有主理人或 `human` 能改。每次改动广播给全员：目标是所有人判断
  「这张卡还要不要做」的依据，悄悄换了等于没人知道。
- 为什么要它：同时推进的链越多，互等的组合越多。限住并发是**预防**，
  比事后检测死锁便宜一个数量级。

### 租约：领了卡就是接了活，别让它静悄悄过期

领卡即开始计租（默认 20 分钟）。还在干就 `beat` 续一次；干完 / 交还 / 退回都会自动清租。

```bash
team task beat TASK-012
```

- 什么时候 beat：一个动作做超 10 分钟没碰队工具，就顺手 beat 一次。
  它只写库、只续时，不改状态，代价极小。
- 过期不是小事：`team tick` 会把过期卡收回 `available`、清掉 assignee，
  并通知原负责人、创建者和主理人。卡没丢，但你的进度掉了。
- 为什么要它：Agent 卡死不报错是常态。租约把「我不动了」这件事变成
  一条能被别人看见的事实，而不是需要谁来猜。

### 调度：team tick 一轮看全图

```bash
team tick              # 真正执行
team tick --dry-run    # 只看会做什么，不动库
```

一轮按固定顺序做六件事：回收过期租约 → 解开依赖已满足的阻塞 → 报出
阻塞超 20 分钟且没登记依赖的卡 → 报消息层的互等 → 互锁信号按阈值升级为
`DEADLOCK_WARNING`（见下节）→ 列出当前可领的卡。

- 权限：要主理人身份（或 human）。它是**编排**动作，不审代码。
- 回收与解锁都会发通知，谁的事谁收到。
- 互等只报不自动解：两个 Agent 都挂着时，该由人决定是改派、拆卡还是降级。
  工具替它猜，容易把「有人在认真等一个答案」误判成死锁。

### 互锁告警：只报不自动解，禁止推脱话术

三类信号会被记成「互锁观察」：

| 信号 | 长什么样 | 什么时候升级 |
|:--|:--|:--|
| 成环尝试 | `task depend` 会成环被当场拒（环不落库），但每次尝试都记一次 | 同一对任务在窗口内重复出现，或首次出现后持续未解 |
| 消息互等 | A 停在对 B 的问题上，B 也停在对 A 的问题上 | 同上（按 Agent 对） |
| 双向阻塞 | 卡 X 的 `block --reason` 引用了 Y 的编号，Y 的 reason 又引用了 X，且两者没登记依赖 | 同上（按任务对） |

- 阈值在 `.agent-team/config.toml` 的 `[deadlock]` 里配：`warn_after_minutes = 10`（首次出现后持续多久告警）、
  `warn_repeats = 2`（窗口内重复见到几次告警）。缺省就是 10 分钟 / 2 次。
- 达到阈值时：写一条 `DEADLOCK_WARNING` 事件，通知当事双方与主理人，
  `team tick` 与 `team board` 的异常段都会展示 `⚠ 互锁 …`。
- **只告警，不自动解**。裁决权在主理人（改派 / 拆卡 / 调序），裁决不了由主理人向用户汇报。
- **禁止「让对方先完成、自己再来」这类推脱话术**。正确动作：把情况发给主理人
  （`team msg send --to 主理人 --type question --body "..." --expects "要个裁决"`），
  等主理人裁决；工具文案与成环报错都会把这句话点出来。
- `task block --reason "等 TASK-003 …"` 里提到了别的任务号、本卡却没登记对它的依赖时，
  会提示 `team task depend <本卡> TASK-003`（只提示，不自动登记）。
  不登记依赖的「等对方」不算阻塞，没有谁会来解。

### 改需求：append，别换卡

```bash
team task append TASK-012 --what "导出按钮改成二级，不要主按钮"
team task rounds TASK-012
```

- 用途：卡做完（或做到一半）用户又提改动。**同一张卡加一轮**，
  上下文、参与者、依赖、里程碑都留着。每追加一轮版本号也 +1（`--what` 就是这次变更的理由）。
- 谁可以：原负责人，或主理人 / 创建者。别人请改用 `task note` 提一句。
- 卡在 `submitted` / `reviewing` 时别 append：先验收或退回，不然
  验收的和改动的会撞在一起。
- `completed` 的卡被 append 会复活回 `available`（清空负责人与租约），
  不硬指派给上一轮的人——他可能已经下班了。
- 每张卡有一份轮次记录，超过 3 轮（第 4 轮起）工具会提醒：改到三轮还叫「小改动」，
  通常是方向错了，该重开一张卡而不是继续叠。

### 改卡片内容：task update，写理由、升版本、留快照

```bash
team task update TASK-012 --priority high --title "新标题" --reason "用户要求先上手机号登录"
team task history TASK-012            # 看所有版本：谁、何时、改了什么、为什么
team task history TASK-012 --version 2   # 看第 2 版的完整快照
```

- 卡是一等公民：标题、描述、验收标准、优先级、角色、审核方式都能改，不用换卡。
- **`--reason` 必填**（≤200 字）；没有字段实际变化会被拒；版本号 +1，
  当前版本的所有内容写一条 `task_versions` 快照（`task show` 会显示 `版本 vN`）。
- 谁可以：原负责人、创建者、主理人、human（与 append 同一口径）。
- 状态限制：`available / claimed / in_progress / blocked` 可改；`submitted / reviewing` 先验收或退回；
  `completed` 用 `append` 复活；`cancelled` 不可改。
- 不动状态、负责人、父任务、里程碑——那些各有自己的命令（`assign` / `transfer` / `create --parent` / `milestone`）。
- 每次修改发 `TASK_UPDATED` 事件并通知负责人、创建者、参与者与主理人。

### 字数上限：说明要精确简洁

写不下就说明该拆卡或另开一张，而不是把卡写成需求文档。超限报 `USAGE_ERROR` 并说明超了多少、上限多少。
旧数据不追溯，只约束新写入。

| 字段 | 上限 |
|:--|:--|
| 任务标题 `title` | 40 字 |
| 描述 `description` | 500 字 |
| 验收标准 `--accept` | 每条 100 字，最多 8 条（不能空条目） |
| `task update --reason` | 200 字 |
| `task append --what` | 280 字 |
| `task note --body` | 200 字 |

### 临时要求：task note，一句话先记下来

```bash
team task note TASK-007 --body "用户说顺便把图标也换掉"   # 干活的顺手记
team note list --status pending                     # 谁都能看
team note triage a1b2c3 append --as "用户确认并入本轮"   # 定性
```

- 场景：用户随口一句「顺便把 X 也改了」，而你现在腾不出手。
  记一句就完事，不必打断手上的活。
- 定性只有主理人 / human 能做，三种结论：`append`（并进当前卡）、
  `newtask`（单开一张）、`ignore`（记下了，不做）。
- 工具**只记结论，不替你执行**：定性后要不要真 append，是人的动作。
  自动执行会把「我以为你在说这个」变成既成事实。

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
- **任务范围内的补充一律挂子任务**（`--parent`）：不要为同一范围内的补充另开平级卡，
  也不要什么都塞进父任务；超出原任务范围的才另开新卡。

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

## 任务里聊天：task say

挂在任务卡下的消息就是这张卡的讨论，任务相关人（负责人、创建者、参与者、主理人、human）
都能看正文和整段对话：

```
team task say TASK-007 "接口字段按 snake_case 来"
team task say TASK-007 --to 阿毛 --type question "字段定了吗" --expects "能不能冻结"
team task show TASK-007            # 讨论段直接看最近 10 条正文
team msg list --task TASK-007     # 局内人看整段对话
```

- 不给 `--to` 就发给负责人；自己就是负责人时发给创建者（再退到主理人）。
- 局外人看不到任务讨论：`msg show` 报 `PERMISSION_DENIED`，`msg list --task` 只回自己收发的，
  `task show` 不出讨论段。
- 未读仍是个人账：整段对话局内人都可见，但只有收件人才欠回复。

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
- 带出来就算已投递：通知的 `status` 会同时置为 `acknowledged`，`inbox` 里的「未处理」
  不会再说一遍。`wait` 拿到的那条、`inbox` 列出来的那条都这么算。
- `inbox` 的「新事件」和尾巴用的是同一套人话翻译，不会出现 `MESSAGE_CREATED` 这种原始事件名。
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

有事件落库时 `wait` 会在几十毫秒内醒来，不用等满一个 `--interval`：`--interval` 只是
「万一没收到唤醒」的兜底上限，不决定响应速度。

### 游标是按过滤条件分记的

「不过滤」一条游标，`--from` / `--task` / `--event` 各自一条，互不干扰：

```bash
team wait --timeout 300s                       # 游标键 ""（不过滤）
team wait --task TASK-001 --timeout 300s       # 游标键 task:<id>
team wait --from 老金 --task TASK-001 --timeout 300s   # 游标键 from:<id>|task:<id>
```

这条不是洁癖：共用一个游标时，`--task TASK-001` 命中一条就把游标推到那条，
中间那些不匹配它的消息、别的任务的事全被跳过，事后再也读不到。等价于「盯一个任务，
就聋了」。分记之后，你在哪个过滤条件上等到哪，就是哪。

输出会带上 `filter_key`，`--format json` 里也有。想彻底手动控制进度，就把
`wait` 返回的 `cursor` 存下来，下次用 `--from-cursor` 续上。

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

## 沟通：欠条、闭环、寻址

消息不只是「送到了」，还要「办完了」。这两个是不同的事，工具分开记：

- **已读**（`status = acknowledged`）：我见过这条。**念过不等于办完。** 收件人 `msg show` 展开正文
  即自动置已读；`reply` 生成的回复一出生就是已读；`msg ack` 只留给「扫一眼标题就算读过、不展开正文」的场合。
- **闭环**（`closed_at` 有值）：这条事聊完了。只有 `reply` / `decline` / `resolve` / `close` 才算。

没闭环的消息会变成**欠条**，挂在两个人的账上。判定只看**线程里最新的一条**：

- `📌 等你回`：**你欠对方一个答复**。最新一条是发给你的 `request` / `question` / `blocker` / `review` / `handoff`。
- `⏳ 你在等`：最新一条是你发出去的同类消息。别人欠你答复，你不用做事，只看进度。

`response` 不产生欠条 —— 别人回你一句「我倾向 B」，你不欠他什么。所以**追问要新发一条
`request`，不要塞在 `reply` 的正文里**：`reply` 恒为 `response`，塞在里面的问题不会变成欠条，会烂掉。

欠条**不靠你记**：你跑的任意一条命令，尾巴都会把它重新念一遍；`team inbox` 第一屏就是它。
收件箱里询问类只出现在欠条段一次，未读段只列 `notification` 这类「看到就行」的消息，每行带
`→ team msg show MSG-x`；notification 类消息在收件箱列出来即置已读，不会赖着不走。

| # | 规则 |
|:--|:--|
| **E1** | 看到 `📌 等你回` 就**当场处理**，不要留到「等会儿」。处理只有三种：`msg reply`、`msg decline --reason`、`msg close`。读正文（`msg show`）会自动置已读，`msg ack` 只是「我看见了」，**都不解除欠条**。 |
| **E2** | 问人必须带 `--expects "我要他回什么"`，一句话。省掉的那一轮来回，就是用户少当一次传话筒。 |
| **E3** | **拒绝比沉默便宜。** 不接这个活、不同意这个方案，就 `msg decline --reason "..."`。沉默是最坏的状态：对方分不清你没看到、在忙、还是不同意，只好去问用户。 |
| **E4** | 找人不猜名字：`--to role:reviewer` / `--to cap:rust` 由系统解析到当下在岗的人。解析不到会**明确报错并列出在岗名单**——别自己随便挑一个发。 |
| **E5** | 结论进字段不进正文：`--verdict approved\|changes_requested\|comment`。让对端能程序化判定，而不是读自然语言猜。 |
| **E6** | 等人用 `team wait --timeout 5m`，**不要 10 秒一轮地短等**。短等是纯 token 浪费，还会把上下文搅浑。 |
| **E7** | 出现 `⚠ 你和 X 互相在等` 就是死锁：两边都不会动。**必须自己拍板，或先回一条打破僵局**，不许继续干等，更不许把这事丢回给用户。 |

一分钟版本：

```bash
team inbox                                   # 第一屏就是欠条
team msg send --to role:reviewer --type review --task TASK-007 \
     --subject "登录接口" --body "两处改动" --expects "能否合入，不能的话要改哪几条"
team wait --timeout 5m --from 老金           # 长等一次，别短等十次
team msg reply MSG-003 --body "改完再合" --verdict changes_requested
team msg decline MSG-005 --reason "这块归 backend，不在我的范围"   # 不接就明确拒绝
```

## 事件流

- `team event list --since <N>`：追加式事件流，只增不改（数据库里有触发器挡 UPDATE/DELETE）。
- `team wait --timeout 5m --event TASK_COMPLETED`：阻塞等自己关心的下一条事件，别用 sleep 轮询烧 token。
- `team inbox`：一次拿全 —— 欠条、我的任务、未读消息、参与中的任务、阻塞、新通知。
- `team next`：我下一步该干什么的建议（欠的回复排在最前面）。

## 写命令的幂等

带 `--request-id <任意稳定 ID>` 的写命令只执行一次，重放会返回首次结果并带 `replayed: true`。
网络/进程抖动重试时带上它，别裸重试。

## 常用命令速查

| 想干的事 | 命令 |
|:--|:--|
| 看整体 | `team board`（主理人 / 目标 / 计数 / 异常 / 待定性备注） |
| 定目标 | `team focus set "登录页改版" --accept "灰度 10% 无报错"` |
| 任命主理人 | `team steward take`（human）· `team steward transfer --to 阿毛 --reason "..."` |
| 跑一轮调度 | `team tick` · `team tick --dry-run` |
| 续租 | `team task beat TASK-001` |
| 改需求不换卡 | `team task append TASK-001 --what "导出按钮改二级"` · `team task rounds TASK-001` |
| 改卡片内容 / 查版本 | `team task update TASK-001 --priority high --reason "用户改主意"` · `team task history TASK-001 [--version N]` |
| 记临时要求 | `team task note TASK-001 --body "顺便换图标"` · `team note list --status pending` |
| 定性备注 | `team note triage a1b2c3 append --as "用户确认并入本轮"` |
| 判协作模式 | `team mode`（看生效值与判据）· `team mode set solo --reason "..."` |
| 下班 / 上班 | `team off --reason "今天收工"` · `team on` |
| 加入项目 | `team join --name 老金 --platform doubao --role backend` |
| 我是谁 | `team whoami` |
| 建任务 | `team task create "标题" --role backend --priority high --description "..." --accept "..."` |
| 找活 | `team task available` |
| 认领 / 开工 / 提交 | `team task claim TASK-001` → `team task start TASK-001` → `team task submit TASK-001` |
| 加入协作 | `team task join TASK-001` |
| 看任务全貌 | `team task show TASK-001` |
| 任务里发言 / 看讨论 | `team task say TASK-001 "..."` · `team msg list --task TASK-001` |
| 拆子任务 | `team task create "补脚本" --parent TASK-001` |
| 看子树 | `team task tree TASK-001` |
| 开/锁里程碑 | `team milestone create "上线二阶段" --due 2026-12-31` · `team milestone lock MS-001` |
| 自己的活自己验 | `team task create "..." --review self` |
| 记坑 / 看坑 | `team pit add "标题" --body "现象+绕法"` · `team pit list` |
| 发消息 / 问人 | `team msg send --to role:reviewer --type review --expects "要什么"` |
| 回 / 拒 / 结案 | `team msg reply MSG-003 --body "..."` · `team msg decline MSG-003 --reason "..."` · `team msg close MSG-003` |
| 看谁欠谁 | `team inbox`（第一屏就是欠条） |
| 查身份要求 | `team access` |
| 汇报阻塞 | `team task block TASK-001 --reason "等前端接口"` |
| 记决策 | `team decision propose "用 SQLite 不引服务端" --scope db` |
| 一串命令一次跑 | `team batch "task claim TASK-001 | task start TASK-001"` |
| 拿上下文 | `team context --task TASK-001 --budget 4000` |
| 重看板 | `team render` |

`--format json` 输出结构化结果（`ok` / `data` / 错误走 stderr），脚本化时用它。
协议版本见 `team --version`，与 `config.toml` 的 `protocol_version` 必须一致。

## 别做的事

- 别在没判协作模式的情况下开工：规则不同，代价也不对称（见开头）。
- 别拿「我按单人模式跑」当省掉 `claim` 的理由——库里可能有别人，状态机也不给后门。
- 别直接 `sqlite3` 改 `state/team.db`，绕过了事件与通知，其他 Agent 会看不到你的动作。
- 别手改 `TASKS.md` 和本文件，下次写命令就被覆盖。
- 别把 token 写进项目目录或提交到 git。
- 别在没 `claim` 的情况下直接 `start`：状态机不允许，会报 `TASK_STATE_INVALID`。
- 被 `MILESTONE_LOCKED` 挡住，说明这个范围已经冻结：另开里程碑，别想着绕过。
- 别把整段调试日志塞进坑：坑是路标，正文有字数上限，会被拒。
- 别自己判断「我没活就下班」：`team off` 只在用户明确说了之后执行。你不声不响地下班，
  用户以为你还在，活就没人接了。
- 别用「删掉 Agent」代替下班：删身份会丢掉历史归属，`off` 才是可逆的暂停。
- 别用 `msg ack` 代替回复：`ack` 只是「我看见了」，欠条照样挂在你名下。读正文（`msg show`）自动已读，不用为清未读专门补 ack。
- 别对消息保持沉默：不接就 `msg decline --reason`。沉默会让对方只好去问用户。
- 别把问题发给「一个名字」就以为完事：对方可能已下班。优先 `--to role:xxx`，系统会跳过下班的人。
- 别说「你先完成我再做」这类推脱话：互相等就是互锁。把情况发给主理人裁决，裁决不了由主理人向用户汇报。
- 别硬凑依赖环：`depend` 成环当场拒绝并计数，重复尝试会升级成 `DEADLOCK_WARNING`。

## 出问题先看这里

| 现象 | 原因 / 处理 |
|:--|:--|
| `PROJECT_NOT_FOUND` | 当前目录不在项目内，`--project <根>` 或 `cd` 到项目根 |
| `AUTH_FAILED` | 本机没凭证或与库内哈希不符：`team join --name <名字> --rotate` |
| `TASK_ALREADY_CLAIMED` | 被别人抢先，`team task available` 换一个 |
| `TASK_STATE_INVALID` | 状态机不允许该动作，看上面的状态图 |
| `AGENT_OFF_DUTY` | 目标已下班，不接派活；确实要派加 `--force`（卡挂到他上班） |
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

/// 第一处内容差异（期望行，实际行）。没有差异返回 None。
/// 只报一处：`--check` 的目的是提醒「该重算了」，不是出 diff 报告，
/// 但一句「哪行不一样」能省掉一轮瞎猜。
pub fn first_mismatch(root: &Path) -> Result<Option<(String, String)>> {
    let config = project::load_config(root)?;
    let conn = db::open_migrated(&project::db_path(root))?;
    let schema = db::migrate::current_version(&conn)?;
    let board = collect(&conn)?;
    let expected = tasks_markdown(&config.project.name, &config.project.id, schema, &board);
    let actual = std::fs::read_to_string(tasks_path(root)).unwrap_or_default();
    let expected = normalize(&expected);
    let actual = normalize(&actual);
    if expected == actual {
        return Ok(None);
    }
    let mut left = expected.lines();
    let mut right = actual.lines();
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) if a == b => continue,
            (a, b) => {
                return Ok(Some((
                    a.unwrap_or("（文件结束）").to_string(),
                    b.unwrap_or("（文件结束）").to_string(),
                )))
            }
        }
    }
}

/// 比较用的归一化：丢掉生成时间那行，把相对时间抹成 `~`
fn normalize(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with("自动生成于") {
            continue;
        }
        let line = scrub_relative_time(line);
        // Agent 的状态列是瞬时的：`offline` 由 last_seen 超阈值推导出来，同一份数据
        // 早上是 `idle`、下午是 `offline`、有人在干活又变 `working`。这类值跟「3s 前」
        // 一样属于时间噪声，不比；要准确状态用 `team agents`。
        out.push_str(&scrub_agent_status(&line));
        out.push('\n');
    }
    out
}

/// 把 Agent 状态列（`| idle |` / `| offline |` 这类整格）抹成 `| ~ |`。
/// 只认这几个固定词，任务状态列用的是徽标（`⏳ 待认领`），不会被误伤。
fn scrub_agent_status(line: &str) -> String {
    let mut out = line.to_string();
    for status in ["idle", "working", "blocked", "waiting", "offline", "off"] {
        out = out.replace(&format!("| {status} |"), "| ~ |");
    }
    out
}

/// 把 `3s 前` / `1m 20s 前` 抹成 `~`
///
/// 必须把时间片段本身截掉，只弹尾部空格是不够的：`0s 前` 会变成 `0s~`，
/// 而 `0s` 和 `1s` 是两个值 —— 秒针一跳，`render --check` 就误报过期。
fn scrub_relative_time(line: &str) -> String {
    let mut out: Vec<char> = Vec::new();
    for ch in line.chars() {
        if ch == '前' {
            // 从已产出的尾部往回吃「1m 20s」这一串
            let mut start = out.len();
            while start > 0 {
                let prev = out[start - 1];
                if prev.is_ascii_digit() || matches!(prev, 's' | 'm' | 'h' | 'd' | ' ') {
                    start -= 1;
                } else {
                    break;
                }
            }
            // 必须真的吃到数字，否则"原因: 前"这种正文会被误伤
            if out[start..].iter().any(|c| c.is_ascii_digit()) {
                out.truncate(start);
                while out.last() == Some(&' ') {
                    out.pop();
                }
                out.push('~');
                continue;
            }
        }
        out.push(ch);
    }
    out.into_iter().collect()
}