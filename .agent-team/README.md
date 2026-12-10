<!-- team-cli-docs v1 · schema v3 · 自动生成，请勿手改 -->

# xy-team · .agent-team 使用说明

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

身份解析顺序：`TEAM_TOKEN` 环境变量 > `--agent` / `TEAM_AGENT_ID` > 本机默认身份。
最终身份以 token 哈希为准，名字只是用来找凭证的。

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

项目：`xy-team` · schema v3 · 文档版本 v1
