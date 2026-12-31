# Agent Team CLI

## V1 技术设计与开发实施文档

**定位：** 面向多个 AI Agent 的本地、项目级协作基础设施。
**版本：** V1.0
**核心语言：** Rust
**运行形态：** Daemonless（无常驻进程）
**存储：** 项目内 SQLite（单文件）
**通信：** 事件驱动 + 拉取 + 轮询等待
**交付形态：** 单一 CLI 二进制

---

## 目录

1. 目标与边界
2. 技术选型与运行形态
3. 目录结构与安装
4. 数据模型
5. 身份与权限
6. 任务状态机
7. 事件与通知
8. CLI 命令参考
9. Wait 机制
10. JSON 输出协议
11. 并发与一致性
12. 测试要求
13. 验收标准
14. Sprint 计划
15. 协同模式与上下班（Agent 执行规范）
16. 与初稿的差异

---

# 1. 目标与边界

## 1.1 背景

多个 AI Agent 同时参与同一个软件项目时，通常靠共享 Markdown、任务清单或聊天记录协作，导致六个反复出现的问题：

1. Agent 不清楚自己的身份和职责。
2. 需要人工阅读大量文档才能找到任务。
3. 任务认领重复。
4. Agent 之间没有结构化通信通道。
5. 一个 Agent 完成后要人类去通知其他 Agent。
6. 历史任务和聊天无限累积，污染上下文。

## 1.2 产品目标

提供一个与 Agent 厂商、运行框架无关的 CLI 协作系统。Agent 通过命令行接入项目，获取身份、任务、消息和执行上下文。

系统负责：身份、任务生命周期、任务认领、消息、决策、依赖、事件记录、上下文动态生成、跨 Agent 事件等待。

**一句话概括：** 项目状态持久化，Agent 行为自主化，协作通信事件化，上下文按需生成。

## 1.3 设计原则

1. 不依赖常驻服务。
2. 不绑定任何 Agent 框架。
3. 状态持久化在项目工作区。
4. 重要操作全部走 CLI。
5. 写操作保证事务一致性。
6. 事件持久化，Agent 离线不丢。
7. 默认只提供与当前 Agent 相关的信息。
8. 历史保留，但不默认进入上下文。
9. 核心功能全部可 JSON 消费。

## 1.4 V1 边界

**V1 实现：** Project / Identity / Task / Message / Event / Wait / Dependency / Decision / Context / Inbox / Next / Storage / Protocol 十三个模块。

**V1 明确不做：** Watchdog 与守护进程、自动唤醒 Agent、云端 Server、多机实时同步、自动任务拆分、AI 自动分配、自动改代码、Git 自动合并、强制文件锁、Web Dashboard、MCP Server、自动注入上下文、替 Agent 决定技术方案。

V1 只做协作基础设施，不代替 Agent 写代码。

两个容易误解的边界，提前写死：

- **同一物理项目目录。** 多 Agent 必须连接同一个 `team.db`。三个 Git Worktree 就是三个数据库，状态不互通。独立 Worktree、跨机器协作留给后续版本。
- **Git 不负责同步状态。** `.agent-team/state/` 已在 `.gitignore` 中，SQLite 不做 Git 合并。共享靠 `team export` / `team import`（见 8.12）。

---

# 2. 技术选型与运行形态

| 类别 | 选型 | 说明 |
|---|---|---|
| 语言 | Rust | — |
| CLI | clap | derive 模式 |
| 数据库 | SQLite | 单文件，WAL |
| 驱动 | rusqlite | 启用 `bundled`，避免 Windows 依赖外部 DLL |
| 序列化 | serde / serde_json | — |
| 配置 | toml 1.0 | — |
| 错误 | anyhow + thiserror | 内部 anyhow，对外结构化错误码 |
| 日志 | tracing | 只写 stderr |
| ID | uuid v4 | 事件、实体主键 |
| 人类可读号 | 自增计数器 | `TASK-001` / `MSG-001` |
| 时间 | UTC Unix 秒 | 显示时转本地时区 |
| 哈希 | sha2 | 凭证校验 |
| 信号 | ctrlc | wait 的优雅退出 |
| 测试 | cargo test | 单元 + 并发 + 端到端 |

**不引入 Tokio。** `wait` 用同步轮询 + 线程休眠实现，单二进制、无运行时依赖，符合 daemonless 定位。

---

# 3. 目录结构与安装

## 3.1 项目内目录

`team init` 之后：

```text
my-project/
├── TASKS.md            # 自动生成的任务看板（人读，别手改）
└── .agent-team/
    ├── config.toml
    ├── README.md       # 自动生成的 Agent 自叙述文档（别手改）
    ├── state/
    │   └── team.db
    ├── context/
    │   ├── project.md
    │   └── decisions/
    ├── agents/          # 人类可读的 Agent 导出，可选
    ├── artifacts/       # 任务交付物
    ├── runtime/         # 临时运行信息，非事实来源
    └── locks/
```

- `config.toml`：项目配置（项目 UUID、名称、创建时间）。
- `state/team.db`：唯一核心状态库。
- `context/project.md`：人类可编辑的项目背景，`team context` 会读取。
- `context/decisions/`：决策的 Markdown 导出，由 `team decision export` 生成。
- `runtime/`：可随时清空，不做持久化。
- `TASKS.md`、`.agent-team/README.md`：由 CLI 生成的两个文档，见 8.15。

## 3.2 默认 `.gitignore`

```gitignore
.agent-team/state/
.agent-team/runtime/
.agent-team/locks/
```

## 3.3 身份凭证存放位置（项目外）

凭证**不放在项目目录里**，避免跟随 Git 泄露到其他机器：

- Windows：`%LOCALAPPDATA%\agent-team\credentials\<project_uuid>\`
- Linux/macOS：`~/.local/share/agent-team/credentials/<project_uuid>/`

目录权限 `700`，文件 `600`。

## 3.4 安装

从 GitHub Releases 装（会自动挑平台、校验 sha256、写 PATH、跑一次 `--version` 自检）：

```powershell
# Windows
irm https://raw.githubusercontent.com/xylitolcode/xy-team/main/scripts/install.ps1 | iex
```

```bash
# Linux / macOS
curl -fsSL https://raw.githubusercontent.com/xylitolcode/xy-team/main/scripts/install.sh | sh
```

指定版本、指定目录、离线包：

```powershell
.\install.ps1 -Version 0.1.1 -InstallDir D:\tools\team
.\install.ps1 -FromPath .\dist\team-v0.1.1-x86_64-pc-windows-msvc.zip -NoPath
```

```bash
./install.sh --version 0.1.1 --install-dir ~/bin
./install.sh --from ./dist/team-v0.1.1-x86_64-unknown-linux-gnu.tar.gz
```

安装脚本可重复执行，重复跑就是覆盖升级。默认落点：

- Windows：`%LOCALAPPDATA%\Programs\team\team.exe`
- Linux/macOS：`~/.local/bin/team`

单二进制 `team`，无运行时依赖。开发时也可以 `cargo install --path .`。

## 3.5 发版与更新检测

自动出三个包：`x86_64-pc-windows-msvc`、`x86_64-unknown-linux-gnu`、`x86_64-apple-darwin`（macOS 用 `macos-15-intel` runner；`macos-14`/`macos-15` 默认标签会解析成 arm64 配置，免费账号拿不到，报 `The configuration 'macos-14-arm64-us-default' is not supported`）。Apple Silicon 靠 Rosetta 2 跑 x64 包，原生 arm64 等有 arm64 runner 再补一格矩阵。命名固定 `team-v<版本>-<target>.zip|.tar.gz`，每个包配一个同名 `.sha256`，另加一份 `latest.json` 清单。

```bash
cargo build --release --locked           # 本机
pwsh scripts/package.ps1                 # 本机出包：dist/ + 校验和 + latest.json
git tag v0.1.1 && git push origin v0.1.1 # CI 出四平台产物并挂到 Release
```

`team update` 有两个动作：`check` 看版本，`apply` 换二进制。

```bash
team update check                    # 只看本机（多副本、本地清单）
team update check --online           # 顺带查远端 Release
team update check --path /usr/local/bin/team

team update apply                    # 拉最新 release，校验后替换当前二进制
team update apply --to 0.1.3         # 装指定版本
team update apply --dry-run          # 只说会做什么
team update apply --manifest x.json  # 走本地清单，离线用
```

`check` 报当前运行的是哪个文件、本机共有几份 `team`（安装目录、`~/.cargo/bin`、PATH 逐个找）、各自版本与相对当前的新旧、清单来自哪（本机文件 / 指定文件 / 远端 GitHub）以及本机 target 有没有对应包。

`apply` 的动作固定为四步：下载 → 校验 sha256 → 取出 `team(.exe)` → 替换当前二进制。Windows 上运行中的 exe 不能覆盖但能改名，所以走「旧文件改名 `.old-<时间戳>` → 新文件就位 → 失败回滚」，旧文件下次 `update` 时清掉；类 Unix 直接 rename，正在跑的进程继续用旧 inode。换完立刻跑一次新二进制的 `--version` 自检，跑不起来就报 `UPDATE_FAILED` 并让人回到安装脚本。

`update apply` 只处理**当前运行的那一份**。本机有多份副本时（PATH 里更靠前的、`~/.cargo/bin` 里的），要么用每一份各跑一次，要么统一用安装脚本覆盖。

协议上认死一份清单 `latest.json`：`version` / `released_at` / `assets[]{target,url,sha256,size}`。本地文件、安装目录、远端 Release 读的都是同一套结构，换来源不改解析。

---

# 4. 数据模型

## 4.0 通用约定

- **主键**：实体表用 UUID v4 TEXT；`events` 另带自增 `id` 作为全局游标。
- **人类可读号**：`tasks.code`、`messages.code` 形如 `TASK-001`、`MSG-001`，由 `counters` 表在同一事务内分配，并发安全。CLI 接受两种写法，输入时先按 code 解析，再回退 UUID。
- **时间**：INTEGER，UTC 秒。
- **JSON 字段**：TEXT 存字符串，出参时反序列化。
- **迁移**：以 `PRAGMA user_version` 为唯一真相，不用业务表字段记录版本（避免"建表前没有表"的循环依赖）。迁移脚本 `include_str!` 进二进制，每条命令启动时检查并在 `BEGIN IMMEDIATE` 中按序应用。

## 4.1 projects

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 项目 UUID |
| name | TEXT | 项目名称 |
| root_path | TEXT | 项目根目录绝对路径 |
| created_at | INTEGER | 创建时间 |
| mode | TEXT | 工作模式：`auto`（默认）/ `concurrent` / `sequential` / `solo`（schema v8） |
| steward_agent_id | TEXT | 当前主理人 Agent id；NULL 表示未任命（schema v11） |
| focus_text | TEXT | 当前目标，一句话（schema v11） |
| focus_acceptance | TEXT | 验收口径，一句话（schema v11） |
| focus_set_by | TEXT | 目标设定者 |
| focus_set_at | INTEGER | 目标设定时间 |
| claim_ttl_minutes | INTEGER | 领卡租约时长（分钟），NULL 用默认 20（schema v11） |
| max_active_tasks | INTEGER | 每人 WIP 上限，NULL 用默认 3（schema v11） |

单行表。`mode` 是**软约束**，不参与权限判断，只影响默认值与提示（见 15 章）。主理人与当前目标见 8.20。

## 4.2 agents

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | Agent UUID |
| name | TEXT | 用户给的名字（项目内唯一），如 `老金` |
| platform | TEXT | 实际所在平台，如 `doubao` / `claude-code` / `codex` |
| role | TEXT | 当前角色 |
| capabilities | TEXT | JSON 数组 |
| status | TEXT | 当前状态 |
| off_duty_at | INTEGER | 下班时刻；NULL 表示在岗（schema v9） |
| off_duty_reason | TEXT | 下班原因，一句话 |
| token_hash | TEXT | 凭证 SHA-256（十六进制） |
| last_seen_at | INTEGER | 最后交互时间 |
| created_at | INTEGER | 创建时间 |

`name` 加唯一索引。状态：`idle` / `working` / `blocked` / `waiting` / `offline`，
查询侧还会多出一个 `off`。

**身份是两层。** `name` 是用户起的名字（“你叫老金，加入这个项目”），`platform` 是它跑在哪个客户端。两者分开存的好处：同一个人换平台不改名字，两个平台上的同一个花名也可能并存（`name` 唯一，所以不能真并存——要区分就换名字）。终端里统一显示成 `老金 (doubao)`。

`name` 允许中文等非 ASCII 字符（1~32 个字符），只挡掉空白与 `/ \ : * ? " < > | .` 这些会破坏路径或终端输出的字符；`platform` 限定小写字母、数字和 `- _ .`。

**`offline` 是推导值，不是系统判定死亡。** 每次命令执行都刷新 `last_seen_at`；超过阈值（默认 900 秒）在查询结果里显示为 `offline`，数据库不写入该值。

**`off`（下班）是另一个维度，不在 `status` 的枚举里。** 它回答的是「接不接活」，由 `off_duty_at` 表达：非 NULL 即下班，与 `status` 正交——一个人可以下班但手上仍有 `in_progress` 的卡。展示时优先级是**意愿 > 观测 > 自报**：`off` → `offline` → `status`。为什么不合进 `status`：`status` 有推导值（`offline`）、有观测语义（`working`），而下班是明确声明且要带时间和原因，混在一起就分不清「他真的说了下班」和「他只是没开窗口」。

## 4.3 tasks

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 任务 UUID |
| code | TEXT | `TASK-001`，唯一 |
| parent_id | TEXT | 父任务；有值就是子任务（schema v4 起由 `--parent` 写入） |
| title | TEXT | 标题 |
| description | TEXT | 描述 |
| role | TEXT | 需要的角色 |
| assignee | TEXT | 负责人 Agent id |
| priority | TEXT | `low` / `normal` / `high` / `urgent` |
| status | TEXT | 见第 6 节 |
| acceptance_criteria | TEXT | JSON 数组 |
| block_reason | TEXT | 最近一次阻塞原因 |
| milestone_id | TEXT | 归属里程碑，外键到 `milestones`（schema v4） |
| review_mode | TEXT | `cross`（默认，别人验）/ `self`（自己验）/ `auto`（提交即完成）（schema v4） |
| completed_by | TEXT | 谁收的尾（schema v4） |
| created_by | TEXT | 创建者 |
| created_at | INTEGER | 创建时间 |
| updated_at | INTEGER | 更新时间 |
| submitted_at | INTEGER | 提交时间 |
| completed_at | INTEGER | 完成时间 |
| lease_expires_at | INTEGER | 领卡租约到期时刻；NULL 表示无租约（schema v11） |
| heartbeat_at | INTEGER | 最近一次 beat 续租时刻（schema v11） |
| round | INTEGER | 当前轮次，老数据为 1（schema v12） |
| version | INTEGER | 内容版本号：建卡为 1，每次 `task update` / `task append` +1（schema v13） |

## 4.3.0 task_versions（schema v13 新增）

每次内容变更一行快照：`id / task_id / version / snapshot（整卡内容 JSON）/ changed（字段名 JSON 数组）/ reason / changed_by / changed_at`，`UNIQUE(task_id, version)`。迁移 0013 为存量任务回填 v1（reason「建卡」）。`deadlock_watches`（schema v13）记录互锁信号计数：`pair_key / kind / parties / first_seen_at / last_seen_at / hits / warned_at`。

索引：`(status, priority)`、`(assignee, status)`、`parent_id`、`milestone_id`、租约到期时间（部分索引，`lease_expires_at IS NOT NULL`）。

## 4.3.1 task_participants（schema v3 新增）

任务可以由负责人之外的 Agent 主动加入，加入者记在这张表里。

| 字段 | 类型 | 说明 |
|---|---|---|
| task_id | TEXT | 任务 id，外键到 `tasks` |
| agent_id | TEXT | 参与者的 Agent id，外键到 `agents` |
| role | TEXT | 自己在任务里的分工，如 `backend` / `review`，可空 |
| joined_at | INTEGER | 加入时间 |

主键 `(task_id, agent_id)`，所以重复加入天然幂等；索引 `agent_id` 供 `task list --participating` 和 `inbox` 使用。

**参与者 ≠ 负责人。** 差别写死在权限上：

- 参与者会收到该任务全部状态变化与指派的通知（和负责人、创建者同一个收件箱）。
- 参与者**不能** `start` / `block` / `submit`，这些仍是负责人权限；想推进就是转正，由创建者 `team task assign`。
- 参与者在 `team inbox` 里单列“参与中”，不和“我的活”混淆。
- 已完成 / 已取消的任务不接受新参与者；负责人自己也不能"加入"自己的任务。

## 4.4 task_dependencies

| 字段 | 类型 | 说明 |
|---|---|---|
| task_id | TEXT | 当前任务 |
| depends_on | TEXT | 前置任务 |
| dependency_type | TEXT | `hard` / `soft` / `interface` |
| created_at | INTEGER | 创建时间 |

主键 `(task_id, depends_on)`。写入前用递归 CTE 做环检测，命中即拒绝：

```sql
WITH RECURSIVE reach(id) AS (
  SELECT :new_depends_on
  UNION
  SELECT d.depends_on FROM task_dependencies d JOIN reach r ON d.task_id = r.id
)
SELECT 1 FROM reach WHERE id = :task_id;
```

## 4.5 messages

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 消息 UUID |
| code | TEXT | `MSG-001`，唯一 |
| from_agent | TEXT | 发送者 |
| to_agent | TEXT | 接收者 |
| task_id | TEXT | 关联任务，可空；挂在任务下的消息是任务讨论，任务相关人（负责人 / 创建者 / 参与者 / 主理人 / human）可看正文与整段对话 |
| type | TEXT | 见下 |
| subject | TEXT | 主题 |
| body | TEXT | 正文 |
| status | TEXT | 见下 |
| verdict | TEXT | schema v7 新增：`approved` / `changes_requested` / `comment`，可空 |
| expects | TEXT | schema v10 新增：发问时声明「我要你回什么」，一句话，可空 |
| root_id | TEXT | schema v10 新增：线程根，回复链聚成一条 |
| closed_at | INTEGER | schema v10 新增：真正结案的时刻。NULL = 还没结案 |
| decline_reason | TEXT | schema v10 新增：明确拒绝的原因 |
| parent_id | TEXT | 被回复的消息 |
| created_at | INTEGER | 创建时间 |
| replied_at | INTEGER | 回复时间 |

类型：`request` / `question` / `response` / `notification` / `blocker` / `handoff` / `review`。
状态：`pending` / `acknowledged` / `resolved` / `closed`。

`verdict` 是给审查用的**机器可读结论**。结论写在 body 里，读的一方只能用自然语言猜
「过了没有」，多 Agent 串联时这一层猜测会把错误放大；单独一列，程序能直接判分支。
列上有 CHECK 约束，取值只能是那三个（或 NULL）。

状态机约束（schema v7 起）：

- `reply` 只在 `pending` / `acknowledged` 的会话上允许；`resolved` / `closed` 拒绝，报
  `MESSAGE_STATE_INVALID`，要接着说就新发一条。
- `reply` 本身证明「读过了」，原消息若还是 `pending` 就地置为 `acknowledged`。
- `msg show` 由收件人展开正文即自动置 `acknowledged`（写 `MESSAGE_ACKNOWLEDGED` 事件、不发通知）；
  发件人或任务内其他相关人查看不改状态。
- `reply` 生成的 `response` 一出生就是 `acknowledged`：它是答复不是待办，不往对方账上留永久未读。
- `ack` 只有收件人能发，留给「扫一眼标题就算读过、不展开正文」的场合；`resolve` 双方都能发。

### 闭环与欠条（schema v10）

`acknowledged` 只表示「我念过这条」，不表示「我办完了」。这两个语义必须分开，否则会出现
最坏的情况：收件人看到消息、准备回、上下文被压缩或进程崩了 —— **游标已经推进，这条再也不
会出现，事却没办，账本上没有任何痕迹**。用户于是被迫在中间问「他回了吗」。

所以另立一个维度：`closed_at`（NULL = 未结案），由这几条路径写入：

| 动作 | status | closed_at | 谁可以 |
|---|---|---|---|
| `msg reply` | 原消息 `pending → acknowledged` | 不写 | 会话双方 |
| `msg decline --reason "..."` | `closed` | 写 | **只有收件人** |
| `msg resolve` | `resolved` | 写 | 会话双方 |
| `msg close` | `closed` | 写 | 会话双方 |
| `msg show`（收件人） | `pending → acknowledged` | 不写 | 只有收件人 |
| `msg ack` | `acknowledged` | **不写** | 只有收件人 |

由此派生两个视图，`team inbox` 第一屏和每条命令的尾巴都用它。**判定只看线程里最新的一条**：

- **欠条（`📌 等你回`）**：最新一条是我收到的 `request` / `question` / `blocker` / `review` / `handoff`，
  且未结案。这是我欠别人的一个答复。
- **等待（`⏳ 你在等`）**：最新一条是我发出的同类消息。别人欠我一个答复，我不用做事，只看进度。

`response` / `notification` 不产生欠条 —— 别人回一句「我倾向 B」，你不欠他什么。否则每轮闲聊都会
留一条谁也不欠的账，欠条就变成噪音了。

推论：**追问要新发一条 `request`，不要塞在 `reply` 的正文里**。`reply` 恒为 `response`，
塞在里面的问题不会产生欠条，就会烂掉。

线程聚合靠 `root_id`（`COALESCE(root_id, id)`），`open_threads[].count` 是整个线程的往来条数。

欠条的意义不是「更细的状态」，是**不依赖 Agent 自觉**：它跑的任意一条命令，尾巴都会重念一遍
还没闭环的事。上下文压缩掉的记忆，由账本替它记着。

V1 只做一对一，不支持群聊。但挂在 task 下的消息视为任务讨论：任务相关人（负责人 / 创建者 /
参与者 / 主理人 / human）可看正文与整段对话，见 8.5。

## 4.6 decisions

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 决策 UUID |
| title | TEXT | 标题 |
| content | TEXT | 内容（Markdown） |
| status | TEXT | `proposed` / `accepted` / `rejected` / `superseded` |
| version | INTEGER | 版本号，从 1 起 |
| supersedes | TEXT | 被替代的决策 id |
| scope | TEXT | 影响范围，如 `backend` / `api` / `global` |
| created_by | TEXT | 创建者 |
| created_at | INTEGER | 创建时间 |

Agent 只能创建 `proposed`；`accepted` / `rejected` 只能由 Human 或 Human 授权的审核者设置。

## 4.7 events

| 字段 | 类型 | 说明 |
|---|---|---|
| id | INTEGER | 自增，全局游标 |
| event_uuid | TEXT | 事件 UUID |
| type | TEXT | 事件类型 |
| actor | TEXT | 操作者 Agent id 或 `human` |
| entity_type | TEXT | `task` / `message` / `agent` / `decision` / `dependency` |
| entity_id | TEXT | 对象 id |
| payload | TEXT | JSON |
| created_at | INTEGER | 时间 |

**追加式，不可修改删除。** 用触发器强制执行，不靠约定：

```sql
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events is append-only'); END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events is append-only'); END;
```

索引：`(id)`、`(type, id)`、`(entity_type, entity_id)`。

## 4.8 notifications

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 通知 UUID |
| event_id | INTEGER | 关联事件 |
| recipient | TEXT | 接收 Agent |
| status | TEXT | `pending` / `acknowledged` / `resolved` |
| created_at | INTEGER | 创建时间 |
| acknowledged_at | INTEGER | 确认时间 |

一个事件可对多个接收者生成通知。索引 `(recipient, status)`。

## 4.9 agent_event_cursors（schema v6 起带 filter_key）

| 字段 | 类型 | 说明 |
|---|---|---|
| agent_id | TEXT | Agent id |
| filter_key | TEXT | 过滤条件键，空串表示"不过滤" |
| last_event_id | INTEGER | 该过滤条件下已读到的最大事件 id |
| updated_at | INTEGER | 更新时间 |

主键 `(agent_id, filter_key)`。**这是 `wait` 的基础**，初稿的 5.x 里没有这张表，必须补上。

v6 之前主键只有 `agent_id`，一个 Agent 一条游标。实测发现这样会丢事件：
`wait --task TASK-001` 命中一条就把唯一的游标推到那条，中间那些不匹配该过滤的
消息、别的任务的事全被跳过，此后再也读不到——盯一个任务就等于聋了。
`filter_key` 由 `Filter::key()` 生成，段序固定：

| 过滤条件 | filter_key |
|---|---|
| 不过滤 | `""` |
| `--from <id>` | `from:<agent-id>` |
| `--task <id>` | `task:<task-id>` |
| `--event <TYPE>` | `ev:<TYPE>` |
| 组合 | 按上面顺序用 `\|` 连接 |

迁移时旧行一律落到 `filter_key = ''`，升级不丢进度。

## 4.10 idempotency（初稿缺失）

| 字段 | 类型 | 说明 |
|---|---|---|
| actor | TEXT | 发起 Agent |
| request_id | TEXT | 客户端传入的幂等键 |
| command | TEXT | 命令名 |
| result_json | TEXT | 首次执行的结果快照 |
| created_at | INTEGER | 创建时间 |

主键 `(actor, request_id)`。命中即直接返回 `result_json`，不产生任何副作用。初稿第 9 节要求幂等却在 schema 里无处安放，属于典型的口头承诺。

## 4.11 counters（初稿缺失）

| 字段 | 类型 | 说明 |
|---|---|---|
| name | TEXT | `task` / `message` |
| value | INTEGER | 当前值 |

`team task create` 在事务内 `UPDATE counters SET value = value + 1 RETURNING value`，据此生成 `TASK-003`。不用 `MAX(code)+1`，那种写法在并发下会撞号。

## 4.12 milestones（schema v4 新增）

给拆任务一个终点。里程碑是"这批就到这儿"的边界，锁定后范围内不再收新卡。

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | UUID |
| code | TEXT | `MS-001`，唯一 |
| title | TEXT | 标题 |
| description | TEXT | 说明 |
| status | TEXT | `open` / `locked` |
| due_at | INTEGER | 截止时间（UTC 秒，可空） |
| created_by | TEXT | 创建者 |
| created_at | INTEGER | 创建时间 |
| locked_at | INTEGER | 锁定时间 |
| locked_by | TEXT | 锁定人 |

规则：

- `lock` 之后，该里程碑下的**新建任务**与**新子任务**一律返回 `MILESTONE_LOCKED`。
  继续拆的正确姿势是另开一个里程碑——边界变了要留痕，不能悄悄加码。
- 锁定/解锁权限：里程碑创建者，或 `human` / `reviewer` / `lead`。
- 子任务默认继承父任务的里程碑，所以父任务在锁定的里程碑里，子任务自动被挡住。
- 任务归属用 `tasks.milestone_id`，不另建关联表：一个任务只属于一个里程碑，多对多在这里没有意义。

## 4.13 pits（schema v4 新增）

项目坑：全员共享的踩坑记录。**读公开，写署名，单条限字。**

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | UUID |
| code | TEXT | `PIT-001`，唯一 |
| title | TEXT | 一句话说清是什么坑 |
| body | TEXT | 现象 + 绕法 |
| tags | TEXT | JSON 数组 |
| task_id | TEXT | 关联任务，可空 |
| status | TEXT | `open` / `resolved` |
| created_by | TEXT | 记录人（写身份由 token 校验，不靠自称） |
| created_at | INTEGER | 记录时间 |
| resolved_by | TEXT | 填坑人 |
| resolved_at | INTEGER | 填坑时间 |

字数上限写在项目的 `config.toml` 里，默认 300 字正文 / 60 字标题：

```toml
[limits]
pit_max_chars = 300
pit_title_chars = 60
```

超限直接拒绝并告诉调用方要砍多少字（`USAGE_ERROR`，details 带 `chars` 与 `limit`）。
理由很实际：坑是路标，不是存档；不限字的话，第一个往里倒调试日志的人就把整块板废了。

## 4.14 agent_tail_cursors（schema v5 新增）

命令尾巴的游标：**这条命令之前的通知已经带给过我了**。

| 字段 | 类型 | 说明 |
|---|---|---|
| agent_id | TEXT | 主键，外键到 `agents` |
| last_event_id | INTEGER | 尾巴已经带到的事件序号 |
| updated_at | INTEGER | 更新时间 |

与 `agent_event_cursors`（`wait` 用的）分开是刻意的：两者语义不同，共用一份会被对方悄悄吃掉事件。`wait` 是"我要阻塞等那一条"，尾巴是"搭车看一眼"。

## 4.15 task_rounds（schema v12 新增）

任务续轮的轮次记录：每张卡有一个"头部 + 若干轮"，round 1 是原始需求，之后每次 `task append` 开一轮。

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 主键 UUID |
| task_id | TEXT | 外键到 `tasks`，级联删除 |
| round | INTEGER | 第几轮（`(task_id, round)` 唯一） |
| what | TEXT | 这一轮要做什么；round 1 是原始需求 |
| status | TEXT | `open`（这一轮未收尾）/ `closed` |
| opened_by / opened_at | TEXT / INTEGER | 谁在何时开的这轮 |
| closed_at / closed_by | TEXT / INTEGER | 何时被谁收尾 |

## 4.16 notes（schema v12 新增）

临时需求备注：干活时用户顺口提的一句"顺便也改一下"，挂在这张卡上，不改状态、不进依赖图，等主理人定性。

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 主键 UUID |
| task_id | TEXT | 外键到 `tasks`，级联删除 |
| agent_id | TEXT | 记下这条备注的人 |
| body | TEXT | 备注正文 |
| status | TEXT | `pending`（等定性）/ `triaged` |
| verdict | TEXT | `append` / `newtask` / `ignore` |
| verdict_note | TEXT | 定性说明 |
| triaged_by / triaged_at | TEXT / INTEGER | 谁在何时定的性 |
| created_at | INTEGER | 记录时间 |

---

# 5. 身份与权限

## 5.1 凭证模型

`team join --name backend-agent` 做三件事：

1. 在 `agents` 表插入记录，生成 `id`。
2. 生成 32 字节随机 token，写入 `credentials/<project_uuid>/backend-agent.token`（项目外，见 3.3）。
3. 数据库只存 `token_hash = sha256(token)`。

之后每条命令通过读 token 计算 hash 与数据库比对来确定身份。**名字本身不是身份**。

## 5.2 身份解析顺序

```text
--agent <name>  >  TEAM_AGENT_ID
```

两者都只是"用哪一份凭证文件"的选择器，不构成身份证明。指向的 token 对不上 `token_hash`，命令直接拒绝。**没有本机默认身份**——同机同 OS 用户跑三个 Agent（Claude Code / Codex / Cursor）共用项目目录时，任何"默认身份"都会把 A 的写命令静默记到 B 头上。`TEAM_TOKEN` 环境变量优先级最高，由调度器逐进程注入。

`team join` 对已存在的 name 不覆盖凭证，复用已有记录；轮换凭证必须显式 `--rotate`。**`join` 本身不校验身份**——它是建立身份的命令，先有身份才能 join 就是鸡生蛋。

名字之外还有 `platform`：它不是身份依据，只是描述"这个 Agent 跑在哪个客户端"。所以同一个名字可以用 `--platform` 补记或纠正，不需要换凭证；换平台要换身份，就换个名字重新 `join`。

## 5.3 权限

角色分 `human` 和 `agent`。

**Human 可以：** 创建/取消任务、分配任务、创建正式决策、审核与完成提交、管理 Agent、导出导入。

**Agent 可以：** 查自己的任务、认领可认领任务、更新自己负责的任务、发消息、提交任务、提建议性决策。

**禁止：** Agent 修改他人负责的任务、冒充其他 Agent 写数据、把决策置为 `accepted`。所有写操作以 token 解析出的 `actor` 落库，命令行传入的 `from` 参数一律忽略。

**主理人（编排权，schema v11）：** 项目级唯一身份，存 `projects.steward_agent_id`，不由角色名充当。`human` 可任命或顶替主理人；主理人或 `human` 可定当前目标、跑 `tick`、给备注定性；`task append` 允许原负责人 / 创建者 / 主理人 / `human`。主理人不写代码、不审代码、不拦消息（详见 8.20）。

V1 不做跨机器身份认证。

## 5.4 命令 × 身份矩阵

代码里只有一张表（`ACCESS_ROWS`）回答"这条命令要不要身份"，`team access` 就是把它打出来。
三种取值：

- `not-needed`：压根不看身份。`init` / `join` / `agents` / `schema` / `access` / `render` / `export` / `import` / `gc` / `update`。
- `optional`：有身份就带上"我的"视角，没有也放行。`task list|show|tree|deps|rounds`、`milestone list|show`、`pit list|show`、`decision list|export`、`event list`、`focus`、`steward`、`board`、`note list`。
- `required`：会改账本，必须有身份。其余全部（认领、推进状态、发消息、记坑、锁里程碑、提决策…）。

两个容易踩的点已经处理掉：

1. **`join` 不再要求身份**。`join` 是建立身份的命令，且它早期在带 `--request-id` 时会被幂等层先校验身份，形成"先有身份才能建身份"的死锁。现在幂等键在 `not-needed` 命令上使用匿名作用域（`@anonymous`），不再拦截。
2. **查询类命令不再被迫传 `--agent`**。之前 `decision list`、`event list`、`gc` 都会先跑一次强制认证，只读场景被挡在门外；现在按矩阵降级为 optional / not-needed。

表里查不到的命令一律按 `required` 处理——宁可多要一个身份，也不把写命令记到别人头上。

---

# 6. 任务状态机

## 6.1 状态

`available` → `claimed` → `in_progress` → `submitted` → `reviewing` → `completed`，旁支 `blocked`，终态 `cancelled`。

## 6.2 合法迁移表

初稿有 `reviewing` 状态却没有进入它的命令，状态悬空就是将来的死锁。这里补齐：

| 当前状态 | 命令 | 目标状态 | 执行者 |
|---|---|---|---|
| available | `task claim` | claimed | 任意 Agent（角色匹配） |
| available / claimed | `task assign` | claimed | 创建者 / human / reviewer / lead（改派） |
| claimed | `task start` | in_progress | assignee |
| in_progress | `task block` | blocked | assignee |
| blocked | `task start` | in_progress | assignee |
| in_progress | `task submit` | submitted | assignee |
| in_progress | `task submit` | completed（`--review auto` 直通） | assignee |
| submitted | `task review` | reviewing | 审核者 / Human / assignee（仅 `--review self`） |
| submitted | `task complete` | completed | 审核者 / Human / assignee（仅 `--review self`） |
| reviewing | `task complete` | completed | 审核者 / Human / assignee（仅 `--review self`） |
| reviewing | `task reject` | in_progress | 审核者 / Human / assignee（仅 `--review self`）（写入原因） |
| available…submitted | `task cancel` | cancelled | Human |
| claimed | `task release` | available | assignee 或 Human |
| claimed / in_progress / blocked / submitted | `task transfer` | 状态不变，只换 assignee | assignee，或创建者 / human / reviewer / lead（必须 `--reason`） |

任何不在表内的迁移一律报 `TASK_STATE_INVALID`，不做隐式纠正。校验与更新在同一个事务内完成，更新语句带 `WHERE id = ? AND status = ?`，`changes() == 1` 才算成功。

收尾前还有一道守卫：任务有未收尾子任务（非 `completed` / `cancelled`）时，`complete` 与 `auto` 直通都返回 `TASK_STATE_INVALID`，details 里列出挡路的子任务编号。这是"漏活"最容易发生的地方，宁可让调用方多跑两条命令。

## 6.3 并发认领

```sql
UPDATE tasks SET status='claimed', assignee=?, updated_at=?
WHERE id=? AND status='available';
```

影响行数为 0 时说明已被抢走，返回 `TASK_ALREADY_CLAIMED` 并附带当前 assignee。10 个进程同时抢一条任务，只能有一个 `changes() == 1`。

---

# 7. 事件与通知

## 7.1 事件类型

```text
AGENT_JOINED  AGENT_ROLE_CLAIMED  AGENT_STATUS_CHANGED
AGENT_OFF_DUTY  AGENT_ON_DUTY

TASK_CREATED  TASK_ASSIGNED  TASK_CLAIMED  TASK_STARTED
TASK_BLOCKED  TASK_SUBMITTED  TASK_REVIEW_STARTED  TASK_REJECTED
TASK_COMPLETED  TASK_CANCELLED  TASK_RELEASED
TASK_PARTICIPANT_JOINED  TASK_PARTICIPANT_LEFT
TASK_LEASE_EXPIRED  TASK_UNBLOCKED  TASK_APPENDED  TASK_UPDATED
DEPENDENCY_CYCLE_BLOCKED  DEADLOCK_WARNING

MESSAGE_CREATED  MESSAGE_REPLIED  MESSAGE_ACKNOWLEDGED  MESSAGE_RESOLVED
MESSAGE_DECLINED  MESSAGE_CLOSED

DECISION_CREATED  DECISION_UPDATED

TASK_DEPENDENCY_CREATED  TASK_DEPENDENCY_RESOLVED

PROJECT_MODE_CHANGED

STEWARD_ASSIGNED  FOCUS_SET  FOCUS_CLEARED
NOTE_ADDED  NOTE_TRIAGED
```

`PROJECT_MODE_CHANGED` 的 payload 是 `{from, to, reason}`，改模式的人记在 `actor` 上。

两个容易误读的：

- `AGENT_STATUS_CHANGED` 只在状态**真的变了**时写一条，`claim` 和 `start` 都落到 `working`，只记首次。payload 带 `{from, to}`。
- `AGENT_OFF_DUTY` / `AGENT_ON_DUTY` 同样只在真的变化时写：重复 `team off` 不产生事件。payload 带 `{since, reason}` 与 `{was_off_since, off_secs}`。
- `TASK_DEPENDENCY_RESOLVED` 只由 `task undepend` 触发，上游任务完成不会自动触发——依赖解除是显式动作，不做隐式推断。

## 7.2 事务一致性

事件写入与业务状态更新必须在同一个 SQLite 事务里。以提交任务为例：

1. 校验 actor 是 assignee。
2. 校验状态为 `in_progress`。
3. `UPDATE tasks SET status='submitted', submitted_at=?`。
4. `INSERT INTO events (type='TASK_SUBMITTED', ...)`。
5. 为审核者生成 `notifications`。
6. `COMMIT`。

任一步失败整体回滚。**不存在"状态改了但事件没写"的中间态。**

## 7.3 游标、投递、确认是三件事

- **Event Cursor**：`agent_event_cursors.last_event_id`，记录"读到哪了"。按过滤条件分条记（见 4.9），互不干扰。
- **Notification Delivery**：`notifications.status`，记录"这条通知有没有真的送到我眼前"。`wait` 拿到一条、命令尾巴念出一条，都算送到，置 `acknowledged`。**只有真正渲染给 Agent 看的那几条会置位**，没念出来的 backlog 保持 `pending`，否则又是一次静默丢件。
- **Message Confirmation**：`messages.status` 的 `acknowledged` 是已读回执，`msg show` 收件人展开、`reply` / `ack` / `decline` / `close` / `resolve` 都会推进；**结案**（`closed_at` 有值）才只由 `reply` / `decline` / `resolve` / `close` 写。已读不等于办完。

约束：

1. 投递可以写 `notifications.status`，游标与投递必须在同一事务里落，避免"尾巴说看过了、收件箱说没看过"。
2. **任何命令都不许替 Agent 做业务结案**（`closed_at`、`resolved`、`closed` 只能由显式消息命令写）；读回执（`acknowledged`）由读动作自动落。
3. `notifications.status = 'resolved'` 目前无人写，留给将来的"事件级已处理"。


---

# 8. CLI 命令参考

CLI 名称：`team`。

## 8.1 全局选项

```text
--agent <name>       选择身份凭证
--format json|text   输出格式，默认 text
--request-id <id>    写命令幂等键
--project <path>     指定项目根，默认向上查找 .agent-team
```

## 8.2 项目

```bash
team init
```

定位根目录、创建 `.agent-team/`、建库、跑迁移、生成项目 UUID 与 `config.toml`、初始化 `context/project.md`。**重复执行幂等，不覆盖已有数据。**

## 8.3 身份

```bash
team join --name 老金 --platform doubao --role backend --capabilities rust,sqlite
team join --name 老金 --platform claude-code      # 补记/纠正平台，不换凭证
team join --name backend-agent --rotate      # 重签凭证，旧凭证立即失效
team claim backend
team whoami
team agents
```

`join` 注册并颁发凭证，同名的重复 `join` 只复用记录、不换凭证；`claim` 认领角色；`whoami` 回显当前解析到的身份、平台、角色与状态；`agents` 列出项目内 Agent（名字 / 平台 / 角色 / 推导状态 / 最近活跃）。

`--name` 是用户起的名字，允许中文；`--platform` 是它实际所在的客户端，取 `doubao` / `claude-code` / `codex` 这类小写标识，可省略。

## 8.4 任务

```bash
team task create "实现登录 API" --role backend --priority high \
  --description "POST /auth/login" --accept "错误码齐全" --accept "有并发测试"
team task create "补一版迁移脚本" --parent TASK-001          # 子任务，继承父任务的里程碑
team task create "改一行文案" --review auto                  # 提交即完成
team task create "独立改造" --review self --milestone MS-001  # 自己的活自己验
team task list [--status available] [--role backend] [--mine] [--participating] [--milestone MS-001]
team task tree TASK-001
team task available
team task available --explain                                # 连被 hard 依赖挡着的卡一起列，带挡路的卡和解耦命令
team task show TASK-001
team task join TASK-001 --role review
team task leave TASK-001
team task leave TASK-001 --member 小美
team task claim TASK-001
team task assign TASK-001 --to backend-agent
team task start TASK-001
team task block TASK-001 --reason "等待数据库结构"
team task submit TASK-001
team task review TASK-001
team task reject TASK-001 --reason "缺少错误码分支"
team task complete TASK-001
team task cancel TASK-001
team task release TASK-001
team task transfer TASK-001 --to backend-agent --reason "重复劳动，文件与归属都归你"
team task say TASK-001 "接口字段按 snake_case 来"               # 在任务里发言，挂在这张卡下
team task say TASK-001 --to 阿毛 --type question "字段定了吗" --expects "能不能冻结"
```

`release` 只对 `claimed` 生效——开工之后按 Ctrl-Z 没有意义。要把**已经开工**的卡交出去（两个人撞到同一张卡、或者换人接手），用 `transfer`：只换负责人，状态原样保留，`--reason` 必填并写进事件流。交棒的人立刻失去推进权，接手的人直接接着跑。没有这一跳时，唯一的出路是 `submit → complete` 把重复劳动坐实，协同就烂在那里。

`--accept` 可重复，落进 `acceptance_criteria` 数组；`--priority` 缺省 `normal`。`assign` 只有创建者 / human / reviewer / lead 能用，且目标 Agent 的角色必须与任务要求的 `role` 一致，差一个就 `PERMISSION_DENIED`。

`--parent` 把新卡挂到已有任务下，成为子任务；父任务已收尾（`completed` / `cancelled`）时拒绝。`--milestone` 指定归属，不写就继承父任务的里程碑；里程碑已锁定时返回 `MILESTONE_LOCKED`，新的任务和子任务都进不来。

`--review` 决定谁来验收：`cross`（默认，创建者 / reviewer / human / lead）、`self`（负责人自己）、`auto`（`submit` 直接 completed）。`self` 的动机很实在：Agent 做完自己的活就该自己验，别让用户在聊天窗口里当传话筒去喊另一个 Agent 来审。

`tree` 打整棵子树（父任务 + 逐层缩进的子任务），顺带给出"未收尾几个"，交接时一眼看完还差哪几块。

`show` 一次给全：描述、验收标准、阻塞原因、参与者、依赖、近期事件、任务讨论——Agent 接手任务前先跑它，比连查四个命令省事。任务讨论只对任务相关人展示：最近 10 条正文，带发言人与时间，没有讨论就不出这一段。

`task say` 是往任务里发言的快捷方式：消息挂在任务卡下（`task_id`），默认发给负责人；自己就是负责人时发给创建者（再退到主理人），多人时用 `--to` 指定。任务相关人（负责人 / 创建者 / 参与者 / 主理人 / human）都能看到这张卡的整段讨论——`task show` 有讨论段、`msg list --task` 给全量、`msg show` 可看任意一条正文；局外人看到的仍只是自己收发的。未读仍是个人账，只有收件人才欠回复。

`join` 是后来者主动加入协作：可重复（幂等），会出现在 `task list --participating` 和 `inbox` 的“参与中”里，并开始接收该任务的通知。`leave` 默认退自己；带 `--member <名字>` 由创建者 / human / reviewer / lead 把别人移出（`--agent` 是全局身份参数，不能拿来做这个，所以另起名）。

## 8.5 消息

```bash
team msg send --to backend-agent --type question --task TASK-001 \
  --subject "接口返回格式" --body "请确认登录接口返回字段。" --expects "字段名与类型"
team msg send --to role:reviewer --type review --task TASK-007 \
  --subject "登录接口" --body "两处改动" --verdict approved
team msg send --to backend-agent --type blocker --body "$(cat reason.txt)"
team msg list [--unread] [--task TASK-001]
team msg show MSG-001                                        # 正文全文、状态、发出与回复时间
team msg reply MSG-001 --body "返回 access_token 和 user 对象。"
team msg reply MSG-001 --body "还差错误码" --verdict changes_requested
team msg decline MSG-005 --reason "这块归 backend，不在我的范围"
team msg close MSG-005
team msg ack MSG-001
team msg resolve MSG-001
```

收件人走 `--to`，不收位置参数；`--type` 缺省 `request`；`--body` 不给就从 stdin 读，长正文不必跟 shell 引号搏斗。发送者由 token 决定，没有 `--from`。

**寻址**：`--to` 除名字外还认两种「谁能干这活」的写法 —— `role:reviewer`、`cap:rust`。
系统在实际在岗（未 `off`）的人里挑一个：优先最近露过面的，其次手上活少的。多个人命中时
会挑一个并**明说还有谁**；一个都没有时**明确报错并列出在岗名单**，不会静默投递到虚空。
名字寻址不做在岗检查（你明确点名了，就发给他，只是会附带一句「他下班了，消息留着」）。

`msg list` 只给一行摘要，为了看板清爽；要读正文用 `msg show`，它给全文、当前状态（`未读` / `已读` / `已解决` / `已关闭`）和发出/回复时间。**收件人 `msg show` 展开正文即自动置已读**（写 `MESSAGE_ACKNOWLEDGED` 事件、不发通知），不用再回来补一条 `msg ack`——`ack` 只留给「扫一眼标题就算读过、不展开正文」的场合。未闭环的消息在摘要行尾标 `·未闭环`。正文只在会话双方之间展开；挂在任务下的消息是任务讨论，任务相关人也能看（见 8.4 的 `task say`），其余第三方拿到 `PERMISSION_DENIED`——私信是私信。

`msg list --task TASK-001` 对任务相关人返回这张卡下的整段对话；对局外人仍只返回自己收发的。`--unread` 永远只算发给我的 `pending` 消息。

`msg reply` 生成的 `response` 一出生就是 `acknowledged`：它是答复不是待办，不会再往对方账上留一条永远清不掉的未读。

`--verdict approved|changes_requested|comment` 给 `send` / `reply` 带上机器可读的结论。摘要行尾显示 `⟨通过⟩` / `⟨要改⟩` / `⟨评论⟩`，JSON 里是 `message.verdict`（没有结论时为 `null`）。审查闭环靠它做判断，别把结论藏在正文里让下一个 Agent 猜。

`reply` 的状态机（schema v7 起收紧）：只能在 `pending` / `acknowledged` 的会话上回复，`resolved` / `closed` 会被 `MESSAGE_STATE_INVALID` 挡回去——要接着说就新发一条，别在死会话上叠尸体。回复成功会把原消息顺手置成 `acknowledged`，所以不会再出现"我明明回了，它还显示未读"。

`--expects "我要你回什么"` 是给发问方用的：一句话说清要什么，能省掉一轮「你到底想让我干嘛」。缺省可空，但对 `request` / `question` / `blocker` / `review` 四类，不给时会提示一句。

`decline` 是 v10 新增的第三条出路：不接这个活、不同意这个方案，就明确拒绝并写理由。**拒绝后自动结案**，不再挂在任何人的欠账里。设计理由很直白：沉默是最坏的沟通状态 —— 对方分不清「没看到」「在忙」「不同意」，只好去问用户，用户就又被拉回来传话了。

## 8.5.1 欠条重放

每条写命令跑完，尾巴除了 `📬 新通知`，还会带两段：

```
📌 等你回（2）
  MSG-012 小美「评审 TASK-003 的方案」· 已欠 8 分钟 · 3 条往来
     他要：能否用方案 B，不能的话卡在哪
⏳ 你在等（1）
  MSG-011 老金「接口定义」· 已等 25 分钟 · 别干等，先干别的或自己拍板
⚠ 你和 小美 互相在等对方的回复，两边都不会动 —— 直接决策，或先回一条打破僵局
```

尾巴最多念 3 条欠条 + 2 条等待，其余给个计数；`team inbox` 念全。等待项要满 **2 分钟**才出现，
免得刚发完消息就被自己的输出念一遍。

互等检测是跨线程的：我发出去还没回的人，正好也有发给我没回的消息 —— 两边都在等，就是死锁。
这种情况工具只提醒、不代做，因为「谁拍板」是业务判断，不是通信问题。

## 8.6 收件箱

```bash
team inbox
```

返回：**欠条（等你回 / 你在等 / 互等告警）**、当前任务、参与中的任务（非我负责）、未读消息（仅「看到就行」类）、新通知、阻塞事项、最近重要事件、未填的坑。默认不含已完成任务与无关历史。

欠条排在最前面，因为「事办完了没」比「消息到了没」重要。JSON 里是 `data.open_threads`，
每项带 `role`（`owed` / `waiting`）、`peer`、`reply_to`（可直接拿去 `msg reply`）、`expects`。

- 询问类消息（`request` / `question` / `blocker` / `review` / `handoff`）只出现在欠条段一次，不在未读段重复念；未读段只剩 `notification` 这类「看到就行」的消息，每行带 `→ team msg show MSG-x`。
- `notification` 类消息被收件箱列出来即置已读；老挂着只会让未读数只增不减，Agent 学会无视它。
- 「新事件」是和命令尾巴、事件流同一套人话翻译（`#id · 谁 · 对象 · 动作 · 时间`）；收件箱列出的通知同时标为已投递（`notifications.status = acknowledged`），下次不再挂着。

## 8.7 下一步

```bash
team next
```

推荐顺序：执行中的任务 → 已解除阻塞的任务 → 高优先级可执行任务 → 待处理请求消息。只给建议，不擅自动手。

## 8.8 上下文

```bash
team context
team context --task TASK-001
team context --task TASK-001 --budget 8000
```

`--budget` 单位是**近似 token 数**，估算公式：CJK 字符按 1 token，其余字符按 4 字符 1 token，误差约 ±20%。输出里带 `budget: {limit, used, truncated}`，`truncated` 为 true 时同时给出被丢弃的段落名单——预算不可观测就等于没有预算。

裁剪顺序（从先丢到后丢）：事件摘要 → 相关消息 → 依赖 → 决策 → 验收标准与任务描述（永不裁剪）。

## 8.9 依赖

```bash
team task depend TASK-002 TASK-001 --type hard
team task undepend TASK-002 TASK-001
```

`TASK-002` 依赖 `TASK-001`。三种类型的区别只有一个：**会不会让下游从 `task available` 里消失**。

| 类型 | 下游还进 `task available` 吗 | 用来表达 |
|---|---|---|
| `hard`（默认） | 上游没完成就不进 | 真做不了：缺表、缺函数、缺环境 |
| `interface` | 进，随时可认领 | 形状定了就能并行：前端照契约写视图，后端补实现 |
| `soft` | 进 | 只是提醒先后顺序，不构成约束 |

成环直接拒绝，返回冲突链路。

`--type` 缺省是 `hard`，所以**建卡时得想一下这条**：前后端对着同一个接口并行，就该用 `interface`。一条 `hard` 能让下游白等一整天，而 `task available` 只会让它安静地消失，不解释原因——看不见的那几张卡最容易被脑补成"死锁"。看不清少了什么就跑 `team task available --explain`，它会把被挡的卡、挡路的上游、以及改成 `interface` 的具体命令一起列出来。

`claim` 本身不校验依赖：`hard` 只影响它出不出现在推荐列表里。这是刻意的，紧急时允许硬上——但也意味着**"没出现在列表里"不等于"不能领"**，别把推荐当门禁。

## 8.10 决策

```bash
team decision propose "统一使用 JWT" --scope backend --body "..."
team decision accept DEC-001
team decision list
team decision export
```

`accept` 只能由 Human 或审核者执行；`supersedes` 链式版本，旧决策自动置为 `superseded`。

## 8.11 事件与 schema

```bash
team event list                       # 最近 50 条
team event list --since 120 --type TASK_SUBMITTED --limit 20
team schema                           # 已建表与 user_version
```

`event list` 是事后复盘和调试用的，只读历史、不动游标；`wait` 是阻塞式等新事件的，会推进它那条过滤条件下的游标并把拿到的事件标为已投递。`schema` 打印每张表的列与索引，迁移是否真的跑过看它最快。

## 8.12 导入导出

```bash
team export --out team-snapshot.json
team import --in team-snapshot.json --mode replace
```

`export` 输出全表 JSON 快照（含 `protocol_version` 与 `schema_version`）。`import` 是**整体替换**，不是合并；目标库非空时必须显式 `--force`。初稿在 `.gitignore` 里排除了 `state/` 却承诺"显式导入导出"，命令在此之前是不存在的，现在补上。

## 8.13 幂等与清理

```bash
team --request-id req-42 task create "实现登录 API" --role backend
team gc --idempotency-days 7
```

`--request-id` 对**写命令**生效（`join`、`claim`、`task.*` 写操作、`msg.send/reply/ack/resolve`、`decision.propose/accept/reject`、`import`），查询命令带了这个参数也照常执行，不进幂等表。

语义：

1. 键是 `(actor, request_id)`，同一个 id 被不同 Agent 用不冲突；复用到另一条命令上返回 `REQUEST_ID_CONFLICT`。
2. 首次执行先在 `idempotency` 落一条空结果占位，执行完成后写回结果 JSON；重复请求直接回放首次结果，`data.replayed = true`，**不再写事件**。
3. 并发同 id：占位靠主键唯一性，抢不到的进程轮询等落地（上限 10 秒），超时返回 `REQUEST_IN_PROGRESS`。
4. 命令失败会撤掉占位，同一个 id 允许原样重试——否则一次网络抖动就把这个 id 烧掉了。
5. 占位超过 60 秒仍未落地（进程被 kill），下次请求接管它，不永久卡死。
6. `team gc` 清掉超期的幂等键，默认 7 天，清完同 id 可再用。

## 8.14 版本与更新

```bash
team --version                        # team 0.1.1 (protocol 1)
team update check                     # 本机：几份副本、各自版本
team update check --online            # 加上远端 Release
team update check --path D:\tools\team\team.exe
team update apply                     # 下载 + 校验 + 替换当前二进制
team update apply --to 0.1.3 --dry-run
```

`--version` 一行里同时给二进制版本和协议版本，脚本两边都能抓；`check` 与 `apply` 的判定规则见 3.5。`apply` 是替换**当前运行的那份**二进制，不碰项目状态库，跟当前目录是哪个项目无关，也不会写事件。

## 8.15 人读文档（render）

```bash
team render              # 重写 TASKS.md 与 .agent-team/README.md
team render --check      # 只检查看板是不是最新的，不写文件
```

两个文件都由 CLI 生成，**不鼓励手改**：

- `TASKS.md`：任务看板。顶部一行汇总（进度条 + 各状态数量），接着是里程碑表（含锁定状态与完成进度）和项目坑表，然后按状态分组：进行中 / 已认领待开工 / 待认领 / 阻塞 / 待审核，已完成和已取消收进 `<details>` 折叠，免得刷屏。有依赖时附一张 mermaid 依赖图（GitHub、飞书都能直接渲染），最后是队友名册与已定决策。任务表里的「归属」列标出父任务、里程碑、自审/直过与子任务进度。
- `.agent-team/README.md`：面向 Agent 的自叙述文档——目录里每个文件是什么、身份两层怎么理解、哪些命令要身份、里程碑与子任务、审核方式、坑板与字数上限、任务状态机、参与者规则、消息与事件、幂等、命令速查、常见错误对照表。

生成时机：**任何写命令成功后都会重写 `TASKS.md`**（派生文件，成本是几毫秒）；`README.md` 带版本标记，只在缺失或标记过期时重写，不会每次动它。文档格式版本变了就升 `docs::DOCS_VERSION`，旧文件会自动更新。写文档失败不影响主命令的结果。

## 8.16 里程碑

```bash
team milestone create "支付对账上线" --due 2026-12-31 --description "二阶段范围"
team milestone list [--status locked]
team milestone show MS-001
team milestone lock MS-001 --reason "范围冻结，不再拆"
team milestone unlock MS-001
```

`--due` 接受 `YYYY-MM-DD` 或 Unix 秒，统一折算成 UTC 当天 00:00。`lock` / `unlock` 需要创建者或 `human` / `reviewer` / `lead`；重复锁/解锁是幂等的空操作，不留噪音事件。`show` 会把它名下的任务一并列出。

## 8.17 项目坑

```bash
team pit add "WAL 在共享盘上锁不住" --body "现象：… 绕法：…" --tags db,fs --task TASK-001
team pit list [--status open] [--search "WAL"]
team pit show PIT-001
team pit resolve PIT-001
team pit reopen PIT-001
```

`add` 必须带身份（记在谁头上），正文也可从 stdin 读；超过 `pit_max_chars` 直接拒绝并报出要砍多少字。`list` / `show` 不需要身份——新来的 Agent 还没 join 就能先看坑，这正是坑板的意义。`add` 和 `resolve` 会给其他所有 Agent 发通知。

## 8.18 工作模式（mode）

```bash
team mode                                          # 当前模式、判据、影响范围
team mode show                                     # 同上
team mode set solo --reason "这轮只有我"            # 锁定单人
team mode set concurrent --reason "三个人一起上"     # 锁定并发
team mode set auto                                  # 交回给现算
```

输出三行：锁定值（含来源）、生效值、判据。`auto` 时「生效值」是现算的：

```text
模式: auto（自动，现算）
生效: concurrent（并发）
判据: 老金 45s 前还在动；TASK-003 由老金进行中
影响: 新任务默认 --review cross；不阻止任何命令，随时可以再加 Agent
```

- **软约束**：只改两件事——`task create` 不给 `--review` 时的默认值（solo → `self`，其余 → `cross`），以及 `inbox` / `mode` 里的一句提示。**不拦任何命令**。solo 之下用户随时能再拉一个 Agent 进来，硬校验会在那一刻把正常协作卡死。
- 判据来自 `agents.last_seen_at`（900 秒窗）与 `tasks` 里别人名下的 `claimed` / `in_progress` 卡，外加有没有待处理的 `handoff` 消息。
- 锁定 `solo` 但还有别人在动，`team mode` / `team inbox` 会加一句 `⚠`，写明要不要改成 concurrent——提醒而已，写命令照常放行。
- 改模式任何有身份的 Agent 都能做，事件流里留 `PROJECT_MODE_CHANGED`（`{from, to, reason}`），谁改的一眼可见。改成原来的值不写事件——事件表只增不删，空转记录会永久留在审计流里。
- `export` / `import` **不搬模式**：模式描述的是「这台机器怎么用」，导入后保持本机的值。

## 8.19 上下班（off / on）

```bash
team off --reason "今天收工，明天上午来"     # 下班：不接活，名字和身份都留着
team on                                     # 上班：撤掉标记
```

```
阿毛 下班了，原因：今天收工，明天上午来
别人不会再给你派活；手上没交的卡还在你名下，走之前该交的交、该留交接的留。
回来时 team on。
```

`off` 是**意愿声明**，和 `offline`（900 秒没执行命令的推导值）是两回事：下班的人可能窗口还开着、`last_seen` 是 10 秒前，看板上照样显示 `off`。展示优先级 `off` > `offline` > `status`。

它影响四处：

- **指派**：`task assign --to 阿毛` 直接拒绝，错误码 `AGENT_OFF_DUTY`。`--force` 是明说的例外，卡挂在他名下等到他上班。
- **模式判定**：`team mode` 的 `auto` 不再把下班的人算作「还在动」。只剩你一个人在岗就是 `solo`，新任务默认 `--review self`，不会卡在 `submitted` 等一个下班的人验收。
- **但卡仍然算并发证据**：下班的人手上没交的卡，判据写成 `TASK-003 由 老金 进行中（已下班，卡没交）`——那些文件可能停在半路，接手的人得先看交接。
- **消息**：照发、照记通知，只给发件人补一句「他下班了，消息会留着」。

三个约束：

- 只在用户明确说了之后才 `off`，Agent 不自行判断「我没活就下班」——用户以为你还在，活就没人接。
- `off` 不清理卡片：它是关闭「派活」入口，不是退出项目。走之前该 `release` 的 `release`，该 `submit` / `block` 的写清原因。
- 重复 `off` / `on` 不写事件，只回一句「本来就在岗 / 已经在岗外了」。

## 8.20 主理人与调度（steward / focus / tick / board）

Agent 互相派活时，任务图的「边」谁都能画：A 等 B 的产物、B 又在等 A 的产物，两边都"在努力"，没人报错，就那么耗着。加聊天、加催促治不好，只能给图收一个编排者。

**主理人不是门卫。** 三条通道照旧：用户 ↔ 干活的人直连，说具体要改什么；用户 ↔ 主理人问进度、定方向；Agent ↔ Agent 照旧互派任务，没有新增审批。主理人只做三件事——**定当前目标、编排任务（改派 / 拆合 / 优先级）、断死锁**；不写代码、不审代码、不拦消息。

```bash
team steward take                                   # 第一任由 human 任命
team steward                                        # 现在是谁、目标是什么
team steward transfer --to 阿毛 --reason "分工调整"
```

- 主理人是**项目级唯一身份**，存在库里（`projects.steward_agent_id`），不是角色名：角色是自由字符串，一个 id 只能指一个人。
- 第一任由 `human` 任命；已有主理人时，只有 `human` 能顶替，`transfer` / `take` 换人必须说明原因（`--reason`），写进事件流。`human` 是用户的代理，换人不等于交权：目标它随时能改回来。Agent 自封不了。

### 当前目标（focus）

```bash
team focus set "登录页改版" --accept "灰度 10% 无报错"
team focus            # 现在在干什么、怎么算完
team focus clear
```

- 目标 ≤80 字 + 验收 ≤160 字，超限直接拒绝。再长就不是目标，是文档。
- 只有主理人或 `human` 能改。每次改动广播全员（`FOCUS_SET` / `FOCUS_CLEARED`）：目标是所有人判断「这张卡还要不要做」的依据，悄悄换了等于没人知道。
- 为什么要它：并行链越多，互等的组合越多。一次只推进一件事是**预防**，比事后检测死锁便宜一个数量级。

### 租约（领卡即计租，beat 续租）

领卡即开始计租（默认 20 分钟，`projects.claim_ttl_minutes` 可覆盖）。还在干就续一次；完成 / 交还 / 退回都会自动清租。

```bash
team task beat TASK-012
```

- 只写库、只续时、不改状态；一个动作超 10 分钟没碰队工具，就顺手 beat 一次。
- 过期后 `team tick` 把卡收回 `available`、清掉 assignee，并通知原负责人、创建者与主理人。

### 调度（tick）

```bash
team tick              # 真正执行
team tick --dry-run    # 只看会做什么，不动库
```

按固定顺序做六件事：回收过期租约 → 解开依赖已满足的 `blocked` → 报出阻塞超 20 分钟且没登记依赖的卡 → 报消息层的互等 → 互锁信号按阈值升级为 `DEADLOCK_WARNING` → 列出当前可领的卡。

- 权限：主理人或 `human`。它是**编排**动作，不审代码。
- 回收与解锁都会发通知，谁的事谁收到。
- 互等只报不自动解：两边都挂着时，由人决定改派、拆卡还是降级。工具替它猜，容易把「有人在认真等一个答案」误判成死锁。

### 互锁告警（只报不自动解，禁止推脱话术）

三类信号记在 `deadlock_watches`（schema v13）：`cycle`（`depend` 成环尝试，环本身当场拒、不落库）、`mutual_wait`（消息层互等）、`blocked_pair`（两张 `blocked` 卡的 `block_reason` 互相引用对方任务号且未登记依赖）。

- 阈值在 `.agent-team/config.toml` 的 `[deadlock]`：`warn_after_minutes`（默认 10）、`warn_repeats`（默认 2）。同一对信号在窗口内重复出现达到 `warn_repeats`，或首次出现后持续 `warn_after_minutes` 仍未解，即升级。
- 升级时写一次 `DEADLOCK_WARNING` 事件（payload 带 kind / parties / hits / elapsed_secs / text / advice），通知当事双方与主理人；`tick` 输出「⚠ 互锁告警 N 对」，`board` 异常段展示 `⚠ 互锁 …`。不自动解：裁决权在主理人（改派 / 拆卡 / 调序），裁决不了由主理人向用户汇报。
- 固定话术：禁止「让对方先完成、自己再来」的推脱；正确动作是先 `msg send --to 主理人 --type question --expects "要个裁决"`。
- `task block --reason` 里提到别的任务号、本卡却没登记对它的依赖时，输出警告并提示 `team task depend <本卡> <对方>`（只提示，不自动登记）。
- `depend` 成环错误带环路径 + 升级指引，每次被拒的尝试写 `DEPENDENCY_CYCLE_BLOCKED` 事件并计数。

### 修改任务与版本历史（task update / history，schema v13）

```bash
team task update TASK-012 --priority high --title "新标题" --reason "用户要求先上手机号登录"
team task history TASK-012              # 所有版本：谁、何时、改了什么、为什么
team task history TASK-012 --version 2  # 第 2 版完整快照
```

- `tasks.version` 建卡为 1；每次 `update` / `append` 版本 +1 并写一条 `task_versions` 快照（整卡内容 JSON + changed 字段名数组 + reason + changed_by + changed_at）。迁移 0013 为存量任务回填 v1（reason「建卡」）。
- `update` 可改 title / description / acceptance（整套替换）/ priority / role / review_mode；`--reason` 必填（≤200 字）；无字段实际变化拒绝；权限同 append；`submitted` / `reviewing` 拒绝、`completed` 提示走 `append`、`cancelled` 不可改；写 `TASK_UPDATED` 事件并通知负责人、创建者、参与者与主理人。`task show` 显示 `版本 vN`。
- 字数上限（`USAGE_ERROR` 说明超多少 / 上限多少，旧数据不追溯）：title ≤40、description ≤500、acceptance 每条 ≤100 且 ≤8 条（不能空条目）、update `--reason` ≤200、append `--what` ≤280、note ≤200。
- 子任务：任务范围内的补充一律 `task create --parent` 挂子任务；超出原范围的才另开新卡。

### 续轮（task append / rounds）

```bash
team task append TASK-012 --what "导出按钮改成二级，不要主按钮"
team task rounds TASK-012
```

- 用户改需求时**同一张卡加一轮**，上下文、参与者、依赖、里程碑都留着；round 1 是原始需求，之后每轮记在 `task_rounds`。
- 权限：原负责人、创建者、主理人或 `human`；别人用 `task note` 提一句。
- `submitted` / `reviewing` 时不接受 append（先验收或退回），已取消的卡也不续轮。
- `completed` 的卡被 append 会复活回 `available`（清空负责人与租约），不硬指派给上一轮的人；超过 3 轮（第 4 轮起）工具会提醒该重开一张卡。

### 临时要求（task note / note triage）

```bash
team task note TASK-007 --body "用户说顺便把图标也换掉"   # 干活的顺手记
team note list --status pending                     # 谁都能看
team note triage a1b2c3 append --as "用户确认并入本轮"  # 主理人或 human 定性
```

- 备注挂在卡上、不改状态、不进依赖图、不占 WIP 额度，等主理人或 `human` 定性：`append`（并进当前卡）/ `newtask`（单开一张）/ `ignore`（记下了，不做）。
- 工具**只记结论，不替你执行**：定性后要不要真 append，是人的动作。自动执行会把「我以为你在说这个」变成既成事实。

### WIP 上限

`projects.max_active_tasks`（默认 3）。领新卡（`task claim`）或派人（`task assign`）时，对方名下 `claimed` / `in_progress` 的卡达到上限就拒绝（`TASK_LIMIT_REACHED`）；已经握在手里的卡继续推进不受影响。

### 一屏简报（board）

```bash
team board          # 加 --format json 给 agent 解析
```

输出五段：主理人是谁、当前目标与验收、`进行中 / 可领 / 阻塞 / 待验收` 计数、异常（租约过期、长时间阻塞、互等、互锁告警）、待定性备注。只读、免身份；它不是「你该干什么」，后者自己从可领列表里挑。`join` 后的首屏提示也指向这里。

---

# 9. Wait 机制

## 9.1 命令

```bash
team wait --timeout 300s
team wait --from 老金 --timeout 300s             # 名字或 id 都收（曾经只比 id，传名字永远超时）
team wait --task TASK-001 --timeout 300s
team wait --event TASK_SUBMITTED --timeout 300s
team wait --interval 2s --timeout 600s
team wait --from-cursor 120 --timeout 60s       # 从指定事件序号之后开始
team wait --task TASK-001 --follow              # 一直跟着打，Ctrl-C 结束
```

每行输出是人话，不是事件名 + UUID 片段：

```
#12  老金 · TASK-003 in_progress → submitted · 提交 · 3s 前
#13  阿毛 · MSG-004 → 老金 「接口字段」 · 新消息 · 8s 前
```

`--follow` 期间每轮 `--timeout` 到期只当作"这一轮没人说话"，继续等，不退出；Ctrl-C 结束并回报共输出多少条。跟随模式只能用于文本输出。

## 9.2 命令尾巴（被动接收）

Agent 不会专门去翻收件箱，但每条命令的输出都会看。所以任何命令成功执行后，**文本输出末尾自动附带"这段时间发给我的新事"**：

```text
📬 新通知
  #6  老金 · MSG-002 → 阿毛 「字段命名」 · 新消息 · 2s 前
  还有 3 条，team inbox 看全
```

- 游标存在 `agent_tail_cursors`，与 `wait` 的 `agent_event_cursors` **分开**：尾巴推进不会把 `wait` 该等的事件吞掉。
- 念出来的那几条同时把 `notifications.status` 置为 `acknowledged`（已投递），收件箱不会再说一遍。没念出来的 backlog 保持 `pending`，下一轮接着念。
- 最多展示 5 条，超出的给计数；`--format json` 不挂尾巴（结构化输出保持干净）。
- `inbox` / `wait` / `event list` / `msg list` 不挂——它们本身就是通知。
- 尾巴失败不影响主命令（附加价值，不是主线）。

## 9.3 批量执行（一次跑一串）

Agent 一条命令一次往返，串行动作很费。`team batch` 用 `|` 把多段命令拼成一次请求：

```bash
team batch "task claim TASK-002 | task start TASK-002 | task submit TASK-002"
```

- 每段是一条完整命令（不带 `team` 前缀），输出按 `──────────` 分隔，标了 `[1/3]` 进度。
- 整串必须加引号：`|` 在 shell 里是管道符，不加引号会被 shell 先切走。
- 段内引号里的 `|` 不切分（`--body "a|b"` 正常）。
- 默认遇错即停，加 `--keep-going` 跑完剩下的；有失败则整条命令退出码 1。
- 外层 `--agent` / `--project` / `--format` 自动继承到各段（段内自己写了以段内为准）。
- 外层 `--request-id R1` 时各段派生子键 `R1#1`、`R1#2`，整串重放不会重复执行。
- `--format json` 下 `data.results` 是逐段结果数组，含 `ok` 与 `error.code`。
- 命令尾巴只在整串结束后挂一次。
- `batch` 不能嵌套 `batch`。

## 9.4 流程

```text
读取游标（按 filter_key 取，如 "task:<id>"）
        |
每一轮：
  唤醒文件的 mtime 变了? ── 是 ──┐
        |                       |
       否                       |
  距上次查询已过 interval? ── 是 ─┤
        |                       |
       否                       v
   看唤醒文件（stat）      查询 id > 游标 且匹配过滤条件的事件
        |                       |
        |                  有结果? ── 是 ──> 推进游标 + 标已投递（同事务）→ 打印，退出码 0
        |                       |
        |                       否
   sleep(50ms)  <───────────────┘
        |
检查超时 / Ctrl+C ──> 超时退出码 2，Ctrl+C 退出码 130
```

## 9.5 实现约束

1. 每次轮询使用**新的只读连接**（`SQLITE_OPEN_READ_ONLY`），不复用长连接。WAL 下读者不阻塞写者，长时间 wait 不会拖住其他人的认领与提交。
2. 响应速度靠**唤醒文件**（`state/wake`）：任何事件落库都会 touch 它，等的人 50ms 内就能醒。
3. `--interval`（默认 1s）只是**兜底轮询上限**，不是响应速度。旧版本二进制写事件不会 touch 唤醒文件，靠这一条照样等得到，不会饿死。
4. 支持超时与 Ctrl+C，`ctrlc` 置位标志后优雅退出。
5. 支持按 Agent、任务、事件类型过滤；每条过滤条件一条独立游标，互不吃掉。
6. 拿到事件时把游标推进与「通知已投递」放在同一事务里，不会出现「游标走了但通知还挂着」。
7. **不替 Agent 做业务结案**：`closed_at` / `resolved` / `closed` 只由显式消息命令（`reply` / `decline` / `close` / `resolve`）写；读回执（`acknowledged`）由 `msg show` 读动作自动落。读到不等于办完，这是可靠性的分界线。
8. 进程被 `kill -9` 也不产生副作用，重启后从游标继续读；唤醒文件残留最多多醒一次，不丢事件。

## 9.6 边界

`wait` 只负责等待和返回事件，不启动其他 Agent、不调用模型、不执行任务、不改代码。收到事件后做什么由 Agent 自己决定。

---

# 10. JSON 输出协议

所有查询命令支持 `--format json`。**stdout 只有结构化结果，日志一律 stderr。**

成功：

```json
{
  "ok": true,
  "protocol_version": "1",
  "data": {}
}
```

失败（退出码非 0）：

```json
{
  "ok": false,
  "protocol_version": "1",
  "error": {
    "code": "TASK_ALREADY_CLAIMED",
    "message": "TASK-001 已被 backend-agent 认领",
    "details": { "assignee": "agent-001" },
    "cause": null
  }
}
```

`cause` 是底层原因的透传位（IO / 数据库错误的原始信息），正常业务错误为 `null`；`details` 因错误而异，可能为 `null`。

错误码固定枚举，按域分组：

| 域 | 错误码 |
|---|---|
| 项目 | `PROJECT_NOT_FOUND`、`PROJECT_ALREADY_INITIALIZED`、`CONFIG_INVALID` |
| 身份 | `AGENT_NOT_FOUND`、`AUTH_FAILED`、`PERMISSION_DENIED` |
| 任务 | `TASK_NOT_FOUND`、`TASK_STATE_INVALID`、`TASK_ALREADY_CLAIMED`、`DEPENDENCY_CYCLE` |
| 消息 | `MESSAGE_NOT_FOUND`、`MESSAGE_STATE_INVALID` |
| 决策 | `DECISION_NOT_FOUND`、`DECISION_STATE_INVALID` |
| 里程碑 | `MILESTONE_NOT_FOUND`、`MILESTONE_LOCKED` |
| 坑 | `PIT_NOT_FOUND` |
| 快照 | `SNAPSHOT_INVALID`、`SNAPSHOT_VERSION_MISMATCH`、`SNAPSHOT_TARGET_NOT_EMPTY` |
| 幂等 | `REQUEST_ID_CONFLICT`、`REQUEST_IN_PROGRESS` |
| 更新 | `NETWORK_ERROR`、`UPDATE_FAILED` |
| 运行 | `TIMEOUT`、`INTERRUPTED`、`USAGE_ERROR`、`IO_ERROR`、`DB_ERROR`、`INTERNAL` |

退出码：

| 码 | 含义 |
|---|---|
| 0 | 成功 |
| 1 | 业务错误（`ok: false`，看 `error.code`） |
| 2 | 用法错误 / `wait` 超时 |
| 3 | 不在项目内（`PROJECT_NOT_FOUND`） |
| 4 | 身份校验失败（`AUTH_FAILED`） |
| 130 | Ctrl+C 中断（`INTERRUPTED`） |

脚本按退出码分五行就够，要细判再看 `error.code`。

`protocol_version` 只做加法：新增字段不改旧字段语义，客户端按需读取。

---

# 11. 并发与一致性

必须保证：

1. 同一任务只有一个成功认领者。
2. 并发写消息不丢。
3. 任务状态不被旧数据覆盖。
4. 重复请求不产生重复副作用。
5. 事件与业务状态始终一致。

SQLite 配置，每次连接建立后执行：

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA synchronous = NORMAL;
```

写事务一律 `BEGIN IMMEDIATE`，在事务开头就拿写锁，避免"读-改-写"之间的升级死锁。遇 `SQLITE_BUSY` 由 `busy_timeout` 自动重试，超过则返回 `INTERNAL` 并在 stderr 提示。

幂等：所有写命令接受 `--request-id`。执行前查 `idempotency`，命中直接回放结果；未命中则在同一事务内执行业务并写入记录。

长时间任务 V1 只记录 `claimed_at`，完整 Lease 与自动接管留给后续版本。

---

# 12. 测试要求

## 12.1 单元测试

注册、角色认领、**任务状态机全迁移表（含非法迁移拒绝）**、消息发送与回复、决策版本更新、依赖环检测、Context 生成与预算裁剪、事件过滤、**凭证校验（伪造 token 被拒）**、**幂等重放**。

## 12.2 并发测试

至少 10 个独立 CLI 进程：

- 同时认领同一任务 → 断言恰好 1 个成功。
- 同时发消息 → 断言全部落库、无重复 `code`。
- 同时更新不同任务 → 断言无状态覆盖。
- 同时查询事件 → 断言无锁超时错误。
- 同时 `wait` → 断言都能收到匹配事件。
- 同一 `--request-id` 重复提交 10 次 → 断言副作用只有一次。

## 12.3 端到端测试

1. 初始化项目。
2. 注册 Backend / Frontend 两个 Agent，各自独立凭证。
3. 创建任务并认领。
4. Frontend 发问 → Backend `wait` 收到 → 回复。
5. Backend 提交 → Frontend `wait` 收到 `TASK_SUBMITTED`。
6. 审核者 `review` → `complete`。
7. Frontend 拉取新上下文，确认已完成任务不在默认上下文中。

---

# 13. 验收标准

- 可初始化项目协作空间。
- 多 Agent 可加入同一项目，身份稳定且互不冒充。
- 可创建、认领、执行、提交、审核、完成任务。
- 不出现重复认领。
- Agent 可互发消息并等待指定 Agent / 任务 / 事件类型。
- Agent 离线期间的事件不丢失。
- 可动态生成任务上下文，并遵守预算。
- 已完成任务不默认进入上下文。
- 决策独立于聊天记录持久化。
- 所有重要操作可追溯，事件表不可篡改。
- 全流程无任何常驻进程。
- 核心功能均可 JSON 输出。
- 重复执行写命令不产生重复副作用。

---

# 14. Sprint 计划

**Sprint 1 · 基础设施**
Cargo 工程、clap 骨架、项目根识别、SQLite 初始化、迁移框架（`user_version`）、config.toml。

**Sprint 2 · 身份与任务**
`join` 与凭证文件、token 校验、角色认领、任务 CRUD、`counters` 发号、原子认领、状态机与迁移校验。

**Sprint 3 · 通信与事件**
消息收发、通知生成、事件写入、游标表、`wait` 轮询与信号处理。

**Sprint 4 · 上下文与协作**
Inbox、Next、Context 与预算、Decision、Dependency 环检测、关联 Agent 自动通知。

**Sprint 5 · 稳定性**
并发测试、幂等表接入、JSON 协议与错误码、`export`/`import`、文档、端到端测试。

---

# 15. 协同模式与上下班（Agent 执行规范）

工具层不限制同一份数据被怎么用：一个 Agent 独占也好，五个同时跑也好，数据库一视同仁。但**用法不同，正确的行为不同**。这一章定义三种模式与各自的硬规则，作为 Agent 的强制约定——不是建议。

这一章的规范文本由 `src/docs.rs` 生成到 `.agent-team/README.md`，Agent 每次开工读到的是它。**改规则只改 `docs.rs`**，手改生成物下次 `render` 就被覆盖。

## 15.1 三种模式

| 模式 | 场景 | 核心假设 | 判错的代价 |
|---|---|---|---|
| **并发** `concurrent` | 多个 Agent 同时在同一项目上跑 | 任何共享资源都可能被别人同时碰 | 抢卡、覆盖别人的改动、重复实现 |
| **接力** `sequential` | A 跑完，用户再叫 B 接手 | 状态在库里交接，不在聊天记录里 | 重复上游的判断、接手到一半的卡 |
| **单人** `solo` | 只有一个 Agent，用户直接对话 | 没有并发，但状态仍要留痕 | 很小，主要是把库当日志 |

三者是**包含关系**：并发 ⊃ 接力 ⊃ 单人。按最严的走，代价是多几次 `claim`、多发两条消息；按最松的走，代价是别人的活被覆盖。所以默认取最严：

> **不确定有没有别人在跑，就当他有。**

## 15.2 工具给判据，Agent 拿主意

模式存在 `projects.mode`（schema v8），默认 `auto`：**存的是假设，不是门禁**。

- `auto`：每次现算。判据是 `agents.last_seen_at` 900 秒窗内有没有别人、`tasks` 里别人名下有没有 `claimed` / `in_progress` 的卡、有没有待处理的 `handoff` 消息。
- 锁定值（`concurrent` / `sequential` / `solo`）：用户明确交代过，就不现算了；观测和锁定冲突时只在 `team mode` / `team inbox` 加一句 `⚠`，**不拒绝任何命令**。

Agent 仍然要自己判断，但判断有了共同的锚：

1. **先跑 `team mode`**，把生效模式和判据抄进首条回复（`按并发模式执行，库里还有老金在跑`）。抄判据比表态有用——判错时用户一眼能看出是哪条判据错了。
2. **再叠加用户措辞**：「一起 / 同时 / 并行 / 两个窗口」→ 并发；「等 X 做完 / 接手 X 的」→ 接力；只对一个人派活且库里无他人痕迹 → 单人。用户的话和库里观测冲突时，以用户为准，并 `team mode set` 记下来。
3. **不确定就按并发走**（三套规则是包含关系，见 15.1）。

`offline` 是推导值而不是死亡判定：一个 Agent 显示 offline 只表示它 900 秒没执行过命令，不代表它不会回来。**未完成的卡按「可能回来」处理，不因 offline 获得接管权。**

## 15.3 硬规则

规则编号稳定，可被任务描述、消息正文引用。这些规则工具**不代劳**：模式只改默认值，剩下的靠 Agent 守。

### 并发 `concurrent`

| # | 规则 |
|---|---|
| A1 | 每条命令显式带身份（`--agent` / `TEAM_AGENT_ID`），不依赖任何默认身份 |
| A2 | 动手前先 `claim`；`TASK_ALREADY_CLAIMED` 就换卡，不对同一张反复重试 |
| A3 | 一个文件同一时间只有一个负责人；改共享文件前确认无人在同一区域，有则先 `msg` 划边界并等待回复 |
| A4 | 完成即 `submit`，并用 `msg --type handoff` 交接给下游，不借用户转达 |
| A5 | 阻塞即 `task block --reason`；等外部输入用 `team wait`，不用 `sleep` 轮询 |
| A6 | 结论落库（`decision propose` / `pit add`）；只在聊天里说过的结论等于没发生 |
| A7 | 不并发执行 `team render`，不手改 `TASKS.md`；提交前统一 render 一次 |
| A8 | 慢命令（`update apply` / `import` / `batch`）重试必须复用同一个 `--request-id` |

### 接力 `sequential`

| # | 规则 |
|---|---|
| B1 | 接手第一步是读状态（`inbox` → `next` → `task show` → `decision list` → `pit list`），不是写代码；读完再问人 |
| B2 | 交接消息四件事齐全：做到哪、下一步、未决问题、坑。缺一项视为未交接 |
| B3 | 上游未 `submit` 的 `in_progress` 卡不接管：要么等，要么 `task transfer --reason` 写明原因 |
| B4 | 不静默推翻上游结论；要改则新提 `decision` 并写明取代哪条 |
| B5 | 会话结束前收尾：未开工 `release`，已开工 `block --reason`，不留 `in_progress` 僵尸卡 |

### 单人 `solo`

| # | 规则 |
|---|---|
| C1 | `claim → start → submit` 一步不少，状态机不为单人开后门 |
| C2 | 建卡默认 `--review self` 或 `auto`，避免卡在等一个不存在的审核者 |
| C3 | 不给自己发消息、不 `wait` 自己；但 `decision` 与 `pit` 照记 |
| C4 | 收尾留可交接摘要（任务描述或 `agents/<名字>/NOTES.md`），便于日后加人 |

### 上下班 `off` / `on`（横跨三种模式）

| # | 规则 |
|---|---|
| D1 | 只在用户明确说了「先下班 / 别干了 / 这段时间不用你」时才 `team off`；Agent 不自行判断「我没活就下班」 |
| D2 | 下班前收尾：未开工 `release`，已开工 `submit` 或 `block --reason`，交接用 `msg --type handoff` 留下；`off` 只管「派活入口」，不清理卡片 |
| D3 | 不派活给 `off` 的人；确实要派（「他明天来干」）用 `--force` 并在消息里说明 |
| D4 | `off` 不是离职：身份、历史、卡、消息都在，`team on` 一句话回来，输出会告诉你名下还有几张没交的卡 |
| D5 | 自己 `off` 了还干活，`claim` / `start` / `inbox` 都会提醒；状态与事实不一致时改状态，别瞒着 |

## 15.4 模式切换

- **单人 → 并发**：立刻补 A1、A3；已持有的卡继续持有，但发 `msg` 声明自己占用的文件范围。
- **并发 → 单人**：别人 900 秒无动作不构成接管理由；先 `msg`，无应答则 `task block --reason "等待 X 无响应"`，或把选择交给用户。
- **接力 → 并发**：一张卡上出现两人时先用 `msg` 定死边界，各自 `claim` 自己的卡，同一张卡不得两人同时 `start`。
- **模式是行为约束，不是数据状态**：切换不重置游标、不重置任务状态，也不产生事件。

## 15.5 边界：为什么不硬校验

明确的取舍：**模式永远不阻止命令**。

- solo 之下用户随时可以再拉一个 Agent 进来。如果 `solo` 会拒绝写命令、或拒绝 `join`，那一刻正常协作就被工具卡死了，而用户只是因为"忘了先改模式"。
- 模式不是权限，也不是状态机的一部分。它描述的是「这台机器现在大概怎么用」，本质是一个会过期的假设，所以默认 `auto` 现算、可随时改回 `auto`。
- 能硬校验的只有事实：`claim` 抢输、状态机非法、里程碑锁定。这些都与模式无关，仍然照旧拒绝。

所以这个功能提供的价值是**省心**，不是**上锁**：solo 时新任务自动 `self` 验收、不用给自己发消息；模式与观测不符时给一句提示。剩下的纪律仍在 15.3，也仍在每个 Agent 自己身上。

## 15.6 上下班：唯一一处「会拒绝」的意愿

`off` 和 `mode` 看着像一类东西（都是人给的、都能改行为），但性质不同，所以待遇也不同：

| | `mode` | `off` |
|:--|:--|:--|
| 表达的是 | 对环境的**假设** | 某个人的**意愿** |
| 会过期吗 | 会（用户随时再开一个窗口） | 不会（只有 `team on` 能改） |
| 判错的代价 | 多几次 `claim` 或多覆盖一次 | 把活派给一个明确说了不做的人 |
| 所以 | 软约束，绝不拦命令 | `assign` 直接拒绝，`--force` 是明说的例外 |

关键区别在于**方向**：mode 的硬校验会挡住「增加参与者」（用户随时加人，是正常操作）；`off` 的拒绝挡的是「把活塞给一个声明不接活的人」，这正是声明本身的含义。前者会把协作卡死，后者只是在执行用户说过的话。

`off` 也不硬到底——`--force` 保留「派给他，明天他上班再干」这种合理场景，消息也照发不误（异步的，他回来能看到）。真正被拦住的只有「假装他还在这里，然后等他响应」。

与模式判定的咬合点在 `auto`：下班的人不计入「还在动」，但名下没交的卡仍算并发证据。这条是本功能最容易做错的地方——如果连卡一起排除，接手的人会以为项目清空了，直接改别人半截的文件。

---

# 16. 与初稿的差异

在保持 V1 范围与技术选型不变的前提下，修了五处会直接影响实现的地方：

1. **身份改为 token 校验。** 删掉"环境变量优先级高于本地默认身份"的表述，`--agent` 只用于选择凭证文件；数据库存 `token_hash`，名字不再构成身份。
2. **补齐 `reviewing` 的入口和出口。** 新增 `task review` / `task reject` / `task release`，并给出完整合法迁移表。
3. **幂等落库。** 新增 `idempotency` 表，所有写命令支持 `--request-id`。
4. **补三张缺失的表。** `agent_event_cursors`、`idempotency`、`counters`；迁移版本改用 `PRAGMA user_version`。
5. **`export` / `import` 命令补上。** 4 节承诺的共享方式在此之前没有对应命令。

另外：`--budget` 明确为近似 token 数并给出估算与裁剪顺序；`events` 用触发器强制只增不改；`wait` 改为每轮短连接，避免长连接拖写；任务与消息 ID 改用 `counters` 发号，杜绝并发撞号；初稿末尾游离的"三个工程约束"已并入第 5 节与 1.4 节。