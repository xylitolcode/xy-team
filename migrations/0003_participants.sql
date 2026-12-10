-- ============================================================
-- schema 0003 —— 任务参与者 + Agent 平台标识
--
-- 1) agents.platform：Agent 实际所在平台（doubao / claude-code / codex …），
--    与 agents.name（用户给它起的花名，如“老金”）是两个维度。
-- 2) task_participants：一个任务除负责人之外，后来者可以主动加入，
--    加入者能收到该任务的全部通知，但不等于负责人，不能代它推进状态。
-- ============================================================

ALTER TABLE agents ADD COLUMN platform TEXT;

CREATE TABLE task_participants (
    task_id    TEXT    NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    agent_id   TEXT    NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    role       TEXT,
    joined_at  INTEGER NOT NULL,
    PRIMARY KEY (task_id, agent_id)
);

CREATE INDEX idx_participants_agent ON task_participants(agent_id);