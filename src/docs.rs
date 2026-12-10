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
use crate::project;
use crate::tasks::{self, Task};
use crate::util::{ago, fmt_utc, now_ts};
use std::path::{Path, PathBuf};

/// 文档格式版本。改了排版就加一，旧文件会被自动重写。
pub const DOCS_VERSION: u32 = 1;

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
    let conn = db::open_readonly(&project::db_path(root))?;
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
    let conn = db::open_readonly(&project::db_path(root))?;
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
}

fn collect(conn: &rusqlite::Connection) -> Result<Board> {
    let tasks = tasks::list(conn, None, None, None)?;
    let agents = agents::list(conn)?;
    let decisions = decisions::list(conn, Some("accepted"), None)?;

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

    Ok(Board { tasks, agents, deps, decisions })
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
    out.push_str("| 任务 | 标题 | 优先级 | 负责人 | 参与者 | 更新 |\n");
    out.push_str("|:--|:--|:--|:--|:--|--:|\n");
    for task in rows {
        let people: Vec<String> = task.participants.iter().map(|p| p.display()).collect();
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {} |\n",
            task.code,
            cell(&task.title),
            priority_meta(&task.priority).0,
            cell(&task.assignee_display()),
            if people.is_empty() { "—".to_string() } else { cell(&people.join("、")) },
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
- 有 hard 依赖没做完的任务不会出现在 `task available` 里，别硬抢。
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
| 汇报阻塞 | `team task block TASK-001 --reason "等前端接口"` |
| 记决策 | `team decision propose "用 SQLite 不引服务端" --scope db` |
| 拿上下文 | `team context --task TASK-001 --budget 4000` |
| 重看板 | `team render` |

`--format json` 输出结构化结果（`ok` / `data` / 错误走 stderr），脚本化时用它。
协议版本见 `team --version`，与 `config.toml` 的 `protocol_version` 必须一致。

## 别做的事

- 别直接 `sqlite3` 改 `state/team.db`，绕过了事件与通知，其他 Agent 会看不到你的动作。
- 别手改 `TASKS.md` 和本文件，下次写命令就被覆盖。
- 别把 token 写进项目目录或提交到 git。
- 别在没 `claim` 的情况下直接 `start`：状态机不允许，会报 `TASK_STATE_INVALID`。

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
    let conn = db::open_readonly(&project::db_path(root))?;
    let schema = db::migrate::current_version(&conn)?;
    let board = collect(&conn)?;
    let expected = tasks_markdown(&config.project.name, &config.project.id, schema, &board);
    let actual = std::fs::read_to_string(tasks_path(root)).unwrap_or_default();
    Ok(expected == actual)
}