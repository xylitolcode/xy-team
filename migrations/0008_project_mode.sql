-- ============================================================
-- schema 0008 —— 工作模式（项目级，默认 auto）
--
-- 这是**软约束**：只影响默认值（新任务的审核方式）与提示文案，
-- 不阻止任何命令。solo 之下用户照样可以随时再拉一个 Agent 进来，
-- 硬校验会把正常协作卡死。
--
-- 取值：
--   auto        每次现算（看谁最近活跃、谁手上有卡）
--   concurrent  并发：多个 Agent 同时跑
--   sequential  接力：A 跑完 B 接手
--   solo        单人
-- ============================================================

ALTER TABLE projects ADD COLUMN mode TEXT NOT NULL DEFAULT 'auto'
    CHECK (mode IN ('auto', 'concurrent', 'sequential', 'solo'));
