# xy-team

多 Agent 本地协作 CLI，二进制名 `team`，Rust 实现，单机单文件数据库（SQLite / WAL）。

## 这个项目要解决什么

同一台机器上跑多个 AI Agent（Claude Code、Codex、Cursor、自建 bot）协作开发时，
没有共享的任务板、消息通道和上下文入口，全靠人类在中间转述，任务状态是口头约定。
`team` 把这几件事落到一个本地库里：任务状态机、点对点消息、事件流、决策记录、上下文快照。

## 技术栈与约束

- Rust 2021，`rust-version = 1.80`；依赖只有 clap / rusqlite(bundled) / serde / toml / uuid / sha2 / ctrlc。
- 状态库：`<项目>/.agent-team/state/team.db`，`PRAGMA user_version` 管 schema 版本，迁移脚本编译进二进制。
- 身份：token（sha256 存库），名字只是选择器；`TEAM_TOKEN` 环境变量优先。
- 所有写操作走 `BEGIN IMMEDIATE` + 条件 UPDATE + `changes()==1` 判定，事件与业务同事务。
- 输出：`--format text|json`，stdout 只有结构化结果，日志与错误一律 stderr。

## 当前进度

Sprint 1 骨架与表结构 → Sprint 2 身份与任务状态机 → Sprint 3 消息 / 事件 / wait →
Sprint 4 inbox / next / context / 依赖 / 决策 → Sprint 5 export / import 已完成。

## 约定

- 文档口径以 `README.md` 为准，代码与文档不一致时先改代码再改文档。
- 改 schema 必须新增迁移文件，不改历史文件；测试从 `migrations/` 目录数文件推版本号。
- 新增命令必须同时补 text 与 json 两种输出，并加进 `tests/` 的端到端用例。
- 破坏性操作（import --force、cancel 任务）必须先确认。

---

项目 ID：`4eea2f2e-1149-41d3-9a3f-e7da9734b9d9`