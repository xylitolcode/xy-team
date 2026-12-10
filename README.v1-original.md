# Agent Team CLI
## V1 技术设计与开发实施文档

**项目定位：** 面向多个 AI Agent 的本地项目协作系统。

**版本：** V1.0  
**核心语言：** Rust  
**运行模式：** Daemonless（无常驻后台进程）  
**存储方式：** Project-local SQLite  
**通信方式：** Event-driven + Pull + Wait  
**部署方式：** 单一 CLI 二进制文件

---

# 1. 项目目标

## 1.1 背景

当多个 AI Agent 同时参与同一个软件项目开发时，通常需要通过共享 Markdown 文档、任务列表或聊天记录进行协作。

传统方式存在以下问题：

1. Agent 不清楚自己的身份和职责。
2. Agent 需要主动阅读大量文档寻找任务。
3. 任务认领容易发生重复。
4. Agent 之间缺少结构化通信。
5. 一个 Agent 完成工作后，需要人类通知其他 Agent。
6. 历史任务和聊天记录不断累积，污染上下文。
7. 项目状态缺少统一、可靠的管理。

## 1.2 产品目标

开发一个独立于 Agent 厂商和运行框架的 CLI 协作系统。

每个 Agent 通过命令行接入项目，获取身份、任务、消息和执行上下文。

系统负责：

- 管理 Agent 身份。
- 管理任务生命周期。
- 管理任务分配和认领。
- 管理 Agent 之间的消息。
- 管理项目决策。
- 管理任务依赖。
- 记录项目事件。
- 动态生成 Agent 所需上下文。
- 支持 Agent 主动等待其他 Agent 的事件。

## 1.3 核心设计原则

1. 不依赖常驻服务。
2. 不绑定任何 Agent 框架。
3. 项目状态持久化在项目工作区。
4. 所有重要操作通过 CLI 完成。
5. 所有写操作保证事务一致性。
6. 事件持久化，不能因 Agent 离线而丢失。
7. 默认只向 Agent 提供与其相关的信息。
8. 历史记录保留，但不默认进入上下文。
9. Agent 可以通过 JSON 接口消费全部核心功能。

---

# 2. V1 功能范围

## 2.1 必须实现（P0）

| 模块 | 功能 |
|---|---|
| Project | 项目初始化、项目识别 |
| Identity | Agent 注册、身份认领、角色管理 |
| Task | 创建、查询、认领、开始、阻塞、提交、完成 |
| Message | Agent 之间发送消息、回复、确认 |
| Event | 事件记录、事件查询、事件拉取 |
| Wait | 等待消息、任务变化、指定 Agent 事件 |
| Dependency | 任务依赖管理 |
| Decision | 项目决策记录 |
| Context | 动态任务上下文生成 |
| Inbox | 个人任务和消息收件箱 |
| Next | 获取 Agent 下一步推荐行动 |
| Storage | SQLite 持久化、数据库迁移 |
| Protocol | JSON 输出 |

## 2.2 暂不实现

以下功能不属于 V1：

- Watchdog / Daemon。
- 自动启动或唤醒 Agent。
- 云端 Server。
- 多机器实时同步。
- 自动任务拆分。
- AI 自动任务分配。
- 自动代码修改。
- Git 自动合并。
- 强制文件锁。
- Web Dashboard。
- MCP Server。
- 自动向 Agent 注入上下文。
- 自动决定项目技术方案。

V1 只负责协作基础设施，不负责代替 Agent 编写代码。

---

# 3. 技术选型

| 类别 | 技术 |
|---|---|
| 语言 | Rust |
| CLI | clap |
| 数据库 | SQLite |
| SQLite 驱动 | rusqlite |
| 序列化 | serde |
| JSON | serde_json |
| 配置 | TOML |
| 错误处理 | anyhow + thiserror |
| 日志 | tracing |
| ID | UUID |
| 时间 | UTC Unix Timestamp |
| 测试 | cargo test |

原则：优先使用成熟、轻量的 Rust Crate，不为了简单功能引入复杂依赖。

V1 不强制使用 Tokio。

CLI 的 wait 使用同步轮询与线程休眠实现。

---

# 4. 项目目录结构

项目初始化后：

```text
my-project/
├── src/
├── backend/
├── frontend/
│
└── .agent-team/
    ├── config.toml
    ├── state/
    │   └── team.db
    ├── context/
    │   ├── project.md
    │   └── decisions/
    ├── agents/
    ├── artifacts/
    └── runtime/
```

说明：

- config.toml：项目配置。
- state/team.db：唯一的核心状态数据库。
- context/project.md：人类可编辑的项目背景。
- context/decisions：决策导出文件。
- agents：可选的人类可读 Agent 配置导出。
- artifacts：任务交付物或协作附件。
- runtime：临时运行信息，不作为持久化事实来源。

数据库不建议提交到 Git。

默认 `.gitignore`：

```gitignore
.agent-team/state/
.agent-team/runtime/
.agent-team/locks/
```

项目协作数据的共享与备份策略在 V1 中采用显式导入导出，不依赖 Git 合并数据库。

---

# 5. 数据模型

所有核心数据存储于 SQLite。

## 5.1 projects

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 项目 UUID |
| name | TEXT | 项目名称 |
| root_path | TEXT | 项目根目录 |
| created_at | INTEGER | 创建时间 |
| schema_version | INTEGER | 数据版本 |

## 5.2 agents

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | Agent UUID |
| name | TEXT | Agent 名称 |
| role | TEXT | 当前角色 |
| capabilities | TEXT | JSON 能力列表 |
| status | TEXT | 当前状态 |
| last_seen_at | INTEGER | 最后交互时间 |
| created_at | INTEGER | 创建时间 |

Agent 状态：

- idle
- working
- blocked
- waiting
- offline

注意：offline 是根据最后活动时间推导的状态，不代表 Agent 被系统主动检测到死亡。

## 5.3 tasks

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 任务 ID |
| parent_id | TEXT | 父任务 |
| title | TEXT | 标题 |
| description | TEXT | 任务描述 |
| role | TEXT | 需要的角色 |
| assignee | TEXT | 负责人 |
| priority | TEXT | 优先级 |
| status | TEXT | 状态 |
| acceptance_criteria | TEXT | 验收条件 JSON |
| created_by | TEXT | 创建者 |
| created_at | INTEGER | 创建时间 |
| updated_at | INTEGER | 更新时间 |
| submitted_at | INTEGER | 提交时间 |

任务状态：

- available
- claimed
- in_progress
- blocked
- submitted
- reviewing
- completed
- cancelled

## 5.4 task_dependencies

| 字段 | 类型 | 说明 |
|---|---|---|
| task_id | TEXT | 当前任务 |
| depends_on | TEXT | 前置任务 |
| dependency_type | TEXT | 依赖类型 |

依赖类型：

- hard
- soft
- interface

禁止形成循环依赖。

## 5.5 messages

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 消息 UUID |
| from_agent | TEXT | 发送者 |
| to_agent | TEXT | 接收者 |
| task_id | TEXT | 关联任务 |
| type | TEXT | 消息类型 |
| subject | TEXT | 主题 |
| body | TEXT | 正文 |
| status | TEXT | 消息状态 |
| created_at | INTEGER | 创建时间 |
| replied_at | INTEGER | 回复时间 |

消息类型：

- request
- question
- response
- notification
- blocker
- handoff
- review

消息状态：

- pending
- acknowledged
- resolved
- closed

支持一对一通信。V1 暂不支持群聊。

## 5.6 decisions

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 决策 UUID |
| title | TEXT | 标题 |
| content | TEXT | 决策内容 |
| status | TEXT | 状态 |
| version | INTEGER | 版本 |
| supersedes | TEXT | 被替代的决策 |
| created_by | TEXT | 创建者 |
| created_at | INTEGER | 创建时间 |

决策状态：

- proposed
- accepted
- rejected
- superseded

## 5.7 events

| 字段 | 类型 | 说明 |
|---|---|---|
| id | INTEGER | 自增事件序号 |
| event_uuid | TEXT | 事件 UUID |
| type | TEXT | 事件类型 |
| actor | TEXT | 操作者 |
| entity_type | TEXT | 对象类型 |
| entity_id | TEXT | 对象 ID |
| payload | TEXT | JSON |
| created_at | INTEGER | 时间 |

事件采用追加式记录，不允许直接修改或删除。

## 5.8 notifications

| 字段 | 类型 | 说明 |
|---|---|---|
| id | TEXT | 通知 UUID |
| event_id | INTEGER | 关联事件 |
| recipient | TEXT | 接收 Agent |
| status | TEXT | 状态 |
| created_at | INTEGER | 创建时间 |
| acknowledged_at | INTEGER | 确认时间 |

通知状态：

- pending
- acknowledged
- resolved

一个事件可以对应多个通知。

---

# 6. CLI 命令设计

CLI 名称：`team`

## 6.1 项目初始化

```bash
team init
```

功能：

1. 定位当前项目根目录。
2. 创建 `.agent-team/`。
3. 创建 SQLite 数据库。
4. 初始化 Schema。
5. 创建项目 UUID。
6. 生成 config.toml。
7. 初始化默认项目上下文。

重复执行时不得覆盖已有数据。

## 6.2 Agent 身份

```bash
team join --name backend-agent
```

注册 Agent。

```bash
team claim backend
```

认领 backend 角色。

```bash
team whoami
```

查看身份。

```bash
team agents
```

查看项目 Agent 列表。

同一 Agent 通过稳定的本地身份凭证恢复原身份，而不是每次启动生成新身份。

V1 身份凭证保存在本机用户私有目录，项目数据库只保存身份标识。

## 6.3 任务管理

```bash
team task create "实现登录 API" \
  --role backend \
  --priority high
```

创建任务。

```bash
team task list
```

查询任务。

```bash
team task available
```

查询可认领任务。

```bash
team task claim TASK-001
```

认领任务。

```bash
team task start TASK-001
```

开始执行。

```bash
team task block TASK-001 \
  --reason "等待数据库结构"
```

标记阻塞。

```bash
team task submit TASK-001
```

提交任务。

```bash
team task complete TASK-001
```

由有权限的审核者确认完成。

所有状态修改必须校验当前状态是否合法。

## 6.4 消息通信

```bash
team msg send agent-001 \
  --type question \
  --task TASK-001 \
  --subject "接口返回格式" \
  --body "请确认登录接口返回字段。"
```

发送消息。

```bash
team msg list
```

查看消息。

```bash
team msg reply MSG-001 \
  --body "返回 access_token 和 user 对象。"
```

回复消息。

```bash
team msg ack MSG-001
```

确认收到。

```bash
team msg resolve MSG-001
```

标记问题已经解决。

## 6.5 个人收件箱

```bash
team inbox
```

返回：

1. 当前任务。
2. 待处理消息。
3. 新通知。
4. 阻塞事项。
5. 最近重要事件。

默认不展示已完成任务和无关历史。

## 6.6 下一步行动

```bash
team next
```

返回当前 Agent 推荐处理的任务。

推荐顺序：

1. 已分配且正在执行的任务。
2. 已解除阻塞的任务。
3. 高优先级可执行任务。
4. 等待处理的请求消息。

系统只提供建议，不擅自启动任务。

## 6.7 动态上下文

```bash
team context
```

获取个人当前上下文。

```bash
team context --task TASK-001
```

获取特定任务上下文。

```bash
team context --task TASK-001 --budget 8000
```

设置上下文预算。

上下文组成：

1. 项目基本信息。
2. 当前角色和职责。
3. 当前任务描述。
4. 验收标准。
5. 有效决策。
6. 直接依赖。
7. 相关消息。
8. 相关事件摘要。

不加载无关历史消息。

## 6.8 任务依赖

```bash
team task depend TASK-002 TASK-001 \
  --type hard
```

表示 TASK-002 依赖 TASK-001。

支持 hard、soft、interface 三种依赖。

禁止循环依赖。

---

# 7. Wait 等待机制

这是 V1 的重要功能。

Agent 不需要 Watchdog，可以主动通过 CLI 等待其他 Agent 的事件。

## 7.1 基本命令

```bash
team wait --timeout 300s
```

等待当前 Agent 相关的新事件，最长 300 秒。

```bash
team wait --from agent-001 --timeout 300s
```

等待指定 Agent 发来的消息。

```bash
team wait --task TASK-001 --timeout 300s
```

等待指定任务的状态变化。

```bash
team wait --event TASK_SUBMITTED --timeout 300s
```

等待指定类型的事件。

## 7.2 工作原理

```text
Agent executes team wait
          |
          v
Read current event cursor
          |
          v
Query matching events
          |
      Has event?
       /     \
     Yes      No
      |        |
      v        v
Return     Sleep 1s
               |
               v
          Check timeout
               |
               v
          Query again
```

## 7.3 Wait 实现要求

1. 不需要后台进程。
2. 默认轮询间隔 1 秒。
3. 支持自定义轮询间隔。
4. 支持超时。
5. 支持 Ctrl+C 退出。
6. 支持指定 Agent、任务、事件类型。
7. 支持返回事件详情。
8. 不自动确认消息。
9. 不自动消费或删除事件。

示例输出：

```text
Waiting for events...

Project: ecommerce
Agent: frontend-agent
Filter: from backend-agent
Timeout: 300s

[10:30:12] Event received

Type: MESSAGE_CREATED
From: backend-agent
Message: MSG-001

Subject:
登录 API 返回格式

Use:
team msg list
```

## 7.4 事件游标

每个 Agent 维护独立的事件读取游标。

使用数据库事件自增序号。

等待时记录当前游标，查询之后产生的匹配事件。

如果 Agent 离线，重新启动后仍可以查询未处理事件。

需要区分：

- Event Cursor：读到哪个事件。
- Notification Acknowledgement：哪些通知已确认。

读取事件不等于确认通知。

这样可以避免 Agent 读取一次事件后，其他命令就无法再获取它。

## 7.5 Wait 的使用边界

Wait 只负责等待和返回事件。

不负责：

- 自动启动其他 Agent。
- 自动调用其他 Agent 的模型。
- 自动执行任务。
- 自动修改代码。

Agent 自己决定收到事件后做什么。

---

# 8. 事件系统

所有重要操作都必须产生事件。

V1 事件类型：

```text
AGENT_JOINED
AGENT_ROLE_CLAIMED
AGENT_STATUS_CHANGED

TASK_CREATED
TASK_ASSIGNED
TASK_CLAIMED
TASK_STARTED
TASK_BLOCKED
TASK_SUBMITTED
TASK_COMPLETED
TASK_CANCELLED

MESSAGE_CREATED
MESSAGE_REPLIED
MESSAGE_ACKNOWLEDGED
MESSAGE_RESOLVED

DECISION_CREATED
DECISION_UPDATED

TASK_DEPENDENCY_CREATED
TASK_DEPENDENCY_RESOLVED
```

事件写入必须和对应业务状态更新处于同一个 SQLite 事务中。

例如：

提交任务时：

1. 校验任务负责人。
2. 校验任务状态。
3. 更新任务为 submitted。
4. 写入 TASK_SUBMITTED 事件。
5. 创建相关 Agent 的通知。
6. 提交事务。

任一步失败，整个事务回滚。

---

# 9. 并发与一致性要求

多个 Agent 可以同时运行 CLI。

必须保证：

1. 同一任务只能被一个 Agent 成功认领。
2. 消息不会因为并发写入丢失。
3. 任务状态不会被旧数据覆盖。
4. 同一请求重复执行不会产生重复副作用。
5. 事件和业务状态保持一致。

SQLite 配置：

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
```

认领任务使用原子条件更新。

所有任务修改使用事务。

对关键命令增加 request_id，支持幂等操作。

对于长时间执行的任务，V1 可以记录认领时间，但完整 Lease 和自动接管机制放入后续版本。

---

# 10. 权限与身份

V1 采用项目级本地协作权限。

至少区分：

- Human
- Agent

Human 可以：

- 创建和取消任务。
- 分配任务。
- 创建正式决策。
- 审核提交结果。
- 管理 Agent。

Agent 可以：

- 查询自己的任务。
- 认领允许认领的任务。
- 更新自己负责的任务。
- 发送消息。
- 提交任务。
- 创建建议性决策。

禁止 Agent 冒充其他 Agent 修改数据。

身份凭证需要绑定当前本机用户和项目，不能只依赖命令行传入的 name。

V1 不实现跨机器身份认证。

---

# 11. JSON 输出协议

所有主要查询命令支持：

```bash
--format json
```

示例：

```bash
team next --format json
```

返回：

```json
{
  "agent": {
    "id": "agent-001",
    "name": "backend-agent",
    "role": "backend"
  },
  "recommended_action": {
    "type": "continue_task",
    "task_id": "TASK-001",
    "reason": "High priority and assigned to you"
  }
}
```

要求：

1. JSON 输出不得混入普通日志。
2. 标准输出只返回结构化结果。
3. 错误信息写入标准错误。
4. JSON 字段保持向后兼容。
5. 协议增加 version 字段。

---

# 12. 测试要求

## 12.1 单元测试

覆盖：

- Agent 注册。
- 角色认领。
- 任务状态转换。
- 消息发送和回复。
- 决策版本更新。
- 任务依赖检测。
- 循环依赖拒绝。
- Context 生成。
- 事件过滤。

## 12.2 并发测试

模拟至少 10 个独立 CLI 进程：

- 同时认领同一个任务。
- 同时发送消息。
- 同时更新不同任务。
- 同时查询事件。
- 同时执行 wait。

预期：

- 同一任务只有一个成功认领者。
- 不出现数据库损坏。
- 不出现状态覆盖。
- 不丢失已提交事件。
- Wait 能够收到匹配事件。

## 12.3 集成测试

完整模拟：

1. 初始化项目。
2. 注册 Backend Agent。
3. 注册 Frontend Agent。
4. 创建任务。
5. Backend 认领任务。
6. Frontend 发送问题。
7. Backend 等待并收到消息。
8. Backend 回复。
9. Backend 提交任务。
10. Frontend 等待并收到任务提交事件。
11. Frontend 获取新上下文。

---

# 13. V1 验收标准

V1 必须满足：

- 可以初始化一个项目协作空间。
- 多个 Agent 可以加入同一个项目。
- 每个 Agent 有稳定身份。
- 可以创建、认领、执行和提交任务。
- 不会出现重复认领。
- Agent 可以相互发送消息。
- Agent 可以等待指定 Agent 的消息。
- Agent 可以等待指定任务的变化。
- Agent 离线期间发生的事件不会丢失。
- 可以动态生成任务上下文。
- 已完成任务不会默认进入上下文。
- 决策可以独立于聊天记录保存。
- 所有重要操作均可追溯。
- 整个系统不需要任何常驻进程。
- 所有核心功能可以通过 JSON 输出供不同 Agent 调用。

---

# 14. V1 开发优先级

建议按以下顺序开发：

**Sprint 1：基础设施**

- Rust Workspace。
- CLI 初始化。
- 项目根目录识别。
- SQLite 初始化。
- 数据库迁移。
- 基础配置。

**Sprint 2：身份与任务**

- Agent 注册。
- 身份恢复。
- 角色认领。
- 任务创建。
- 任务查询。
- 原子认领。
- 任务状态机。

**Sprint 3：通信与事件**

- 消息发送。
- 消息回复。
- 通知机制。
- 事件记录。
- 事件查询。
- Wait 命令。

**Sprint 4：上下文与协作**

- Inbox。
- Next。
- Context。
- Decision。
- Task Dependency。
- 自动通知相关 Agent。

**Sprint 5：稳定性**

- 并发测试。
- 幂等处理。
- JSON 协议。
- 错误处理。
- 文档。
- 完整端到端测试。

---

# 15. V1 最终产品定义

Agent Team CLI 是一个本地项目级 Agent 协作基础设施。

它不负责运行 Agent，不负责启动 Agent，也不负责控制 Agent 的模型。

它负责让多个 Agent 在同一个项目中：

- 拥有稳定身份。
- 获取明确任务。
- 共享必要信息。
- 进行结构化沟通。
- 感知其他 Agent 的工作进展。
- 等待任务和消息事件。
- 自动完成协作状态交接。

核心使用流程：

```bash
team join
team inbox
team next
team context --task TASK-001
team wait --task TASK-001 --timeout 300s
team task submit TASK-001
```

**核心设计理念：项目状态持久化，Agent 行为自主化，协作通信事件化，上下文按需生成。**

我额外建议补上的三个工程约束
这三个问题不一定影响第一版功能，但会影响后续架构。
1. Agent 身份不能只依赖本机默认配置
假设三个 Agent 都在同一台机器上运行：
Claude Code
Codex
Cursor


它们可能使用同一个操作系统用户。

如果 CLI 只有一个全局身份配置，就会出现三个 Agent 实际上共用一个身份的问题。

建议支持：
team join --name backend-agent
team join --name frontend-agent


通过环境变量指定当前执行身份：
TEAM_AGENT_ID=agent-backend team inbox


也可以：
team --agent agent-backend inbox


优先级：

--agent > TEAM_AGENT_ID > 本地默认身份。

每个 Agent 的身份凭证独立保存，不能仅靠 Agent 自己传入一个名字来冒充身份。
2. 第一版明确支持范围：同一物理项目目录
这里有个容易忽略的问题。

如果三个 Agent 分别使用三个 Git Worktree：
project/
project-backend/
project-frontend/


那么它们各自的 .agent-team/state/team.db 并不是同一个数据库。

自然也就无法实时共享任务状态。

因此 V1 建议明确：

多个 Agent 必须连接同一个协作数据库。

第一版先支持同一物理项目目录下的多 Agent 并发执行。

独立 Worktree、跨机器协作放到后续版本，届时增加共享状态目录或中央 Server。

不要让用户误以为 Git 同步会自动同步 SQLite。
3. Wait 必须避免重复消费
例如：
team wait --from agent-backend --timeout 300s


收到事件后返回，但不要自动把消息标记为已处理。

否则可能出现：
1. Agent 收到消息。
2. Agent 还没来得及处理就崩溃。
3. 消息已经被标记为已读。
4. 重启后找不到消息。
正确做法是：
- Event 可以重复读取。
- Notification 独立确认。
- Message 独立解决。
- 只有明确执行 ack 才改变确认状态。
这才是可靠的协作系统。