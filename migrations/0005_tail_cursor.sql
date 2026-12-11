-- ============================================================
-- schema 0005 —— 命令尾巴的通知游标
-- 每条命令跑完顺手把"我还没见过的事件"带出来，看过就不重复。
-- 与 wait 的游标分开：wait 是阻塞等一条，尾巴是搭车看一眼，两个语义不能互相吃掉。
-- ============================================================

CREATE TABLE agent_tail_cursors (
    agent_id      TEXT PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
    last_event_id INTEGER NOT NULL DEFAULT 0,
    updated_at    INTEGER NOT NULL
);