-- ============================================================
-- schema 0006 —— wait 的事件游标按过滤条件分叉
--
-- DEC-002 当初定的是「一个 Agent 一个事件游标，不按过滤条件分叉」，理由是
-- 过滤组合多，分叉怕乱。实际跑下来它会把事件吃掉：
--   wait --task TASK-001 命中一条时，游标直接跳到那条的 id，
--   中间那些不匹配该过滤的事件（别的任务、别人发来的消息）就此永远读不到。
-- 命令尾巴早就为同一个问题单开了 agent_tail_cursors（0005），
-- 这里给 wait 的游标补上 filter_key，两个语义才算对齐。
--
-- 键的形态：空串 = 不过滤，其余形如 from:<id>|task:<id>|ev:<TYPE>，
-- 顺序固定，由代码里 Filter::key() 生成。空串与旧数据一一对应，
-- 旧库升级后进度不丢；新键按需惰性建行。
-- ============================================================

CREATE TABLE agent_event_cursors_v6 (
    agent_id      TEXT    NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    filter_key    TEXT    NOT NULL DEFAULT '',
    last_event_id INTEGER NOT NULL DEFAULT 0,
    updated_at    INTEGER NOT NULL,
    PRIMARY KEY (agent_id, filter_key)
);

INSERT INTO agent_event_cursors_v6 (agent_id, filter_key, last_event_id, updated_at)
SELECT agent_id, '', last_event_id, updated_at FROM agent_event_cursors;

DROP TABLE agent_event_cursors;

ALTER TABLE agent_event_cursors_v6 RENAME TO agent_event_cursors;
