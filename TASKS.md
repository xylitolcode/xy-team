<!-- team-cli-docs v12 · schema v13 · 自动生成，请勿手改 -->

# xy-team · 任务看板

自动生成于 2026-12-31 03:39 UTC · 数据源 `.agent-team/state/team.db`

> 这个文件由 `team` CLI 生成，改它没用：任何写命令都会整份重写。
> 要动任务请用 `team task ...`，看板会跟着更新。

## 一眼看完

| 进度 | 进行中 | 已认领 | 待认领 | 阻塞 | 待审核 | 完成 | 取消 |
|:--|--:|--:|--:|--:|--:|--:|--:|
| `█████████████░░░░░░░` 67% | 0 | 0 | 2 | 0 | 0 | 4/6 | 0 |

## ⏳ 待认领 · 2

| 任务 | 标题 | 优先级 | 负责人 | 参与者 | 归属 | 更新 |
|:--|:--|:--|:--|:--|:--|--:|
| `TASK-005` | 对账任务卡 | 🟡 normal | 待认领 | — | 自审 | 22h 前 |
| `TASK-006` | 补脚本 | 🟡 normal | 待认领 | — | 自审 | 22h 前 |

<details>
<summary><b>✅ 已完成 · 4</b>（点开看明细）</summary>

| 任务 | 标题 | 优先级 | 负责人 | 参与者 | 归属 | 更新 |
|:--|:--|:--|:--|:--|:--|--:|
| `TASK-001` | 落地 --request-id 幂等 | 🟠 high | main-agent | — | — | 20d 前 |
| `TASK-002` | 补 task assign（人类指派任务） | 🟡 normal | main-agent | — | — | 20d 前 |
| `TASK-003` | release 打包与安装 | 🟡 normal | main-agent | — | — | 20d 前 |
| `TASK-004` | README 与实际输出逐条复核 | 🟢 low | main-agent | — | — | 20d 前 |

</details>

## 🧑‍🤝‍🧑 队友

| 名字 | 平台 | 角色 | 状态 | 最近活跃 |
|:--|:--|:--|:--|--:|
| human | — | human | offline | 27m 前 |
| main-agent | — | backend | offline | 20d 前 |
| 老金 | — | human | offline | 22h 前 |

## 📌 已定决策

- DEC-004 **导入是整体替换，不做合并**（storage）
- DEC-003 **schema 版本由 PRAGMA user_version 与迁移文件对齐**（storage）
- DEC-002 **一个 Agent 一个事件游标，不按过滤条件分叉**（events）
- DEC-001 **身份以 token 为准，名字只是选择器**（security）

---

<sub>项目 ID `4eea2f2e-1149-41d3-9a3f-e7da9734b9d9` · schema v13 · `team render` 可手工重算本文件</sub>
