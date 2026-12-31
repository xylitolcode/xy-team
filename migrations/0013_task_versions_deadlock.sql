-- ============================================================
-- schema 0013 —— 任务版本快照 + 互锁观察（deadlock watches）
--
-- 1) 任务是一等公民：任务内容会被改，改动必须留痕
--    每张卡有一个版本号；每次内容变更（建卡 / update / append）都写一条
--    task_versions 快照，带理由和改动人。快照是整卡内容的 JSON，
--    改坏了能照着回滚，事后能说清「当时这张卡长什么样」。
--
-- 2) 互锁（死锁）信号按阈值升级
--    deadlock_watches 不是业务数据，是「同一对互等信号被重复看见」的计数器：
--    tick 每次看到就 hits+1；达到阈值后写一次 DEADLOCK_WARNING 并通知双方与主理人。
--    不自动解——工具只负责把「你们在互相等」变成一条能被看见的事实。
-- ============================================================

-- 当前版本号。老数据都是 1
ALTER TABLE tasks ADD COLUMN version INTEGER NOT NULL DEFAULT 1;

-- 每次内容变更一行。snapshot 是整卡内容（title/description/role/priority/
-- acceptance/review_mode/milestone/parent/round/status），changed 是字段名数组。
CREATE TABLE task_versions (
    id          TEXT PRIMARY KEY,
    task_id     TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    version     INTEGER NOT NULL,
    snapshot    TEXT NOT NULL,
    changed     TEXT NOT NULL DEFAULT '[]',
    reason      TEXT NOT NULL,
    changed_by  TEXT NOT NULL,
    changed_at  INTEGER NOT NULL,
    UNIQUE (task_id, version)
);

CREATE INDEX idx_task_versions_task ON task_versions(task_id, version);

-- 回填：每张现有任务都是 v1，理由写「建卡」
INSERT INTO task_versions (id, task_id, version, snapshot, changed, reason, changed_by, changed_at)
SELECT lower(hex(randomblob(16))),
       t.id,
       1,
       json_object(
           'title', t.title,
           'description', COALESCE(t.description, ''),
           'role', t.role,
           'priority', t.priority,
           'acceptance', json(COALESCE(t.acceptance_criteria, '[]')),
           'review_mode', COALESCE(t.review_mode, 'cross'),
           'milestone', (SELECT code FROM milestones m WHERE m.id = t.milestone_id),
           'parent', (SELECT code FROM tasks p WHERE p.id = t.parent_id),
           'round', COALESCE(t.round, 1),
           'status', t.status
       ),
       '[]',
       '建卡',
       t.created_by,
       t.created_at
FROM tasks t;

-- 互锁观察：同一对信号的计数与告警时间
CREATE TABLE deadlock_watches (
    pair_key      TEXT PRIMARY KEY,
    -- cycle（成环尝试）/ mutual_wait（消息互等）/ blocked_pair（双向阻塞）
    kind          TEXT NOT NULL,
    -- JSON 数组：当事方标签（Agent 名或任务号）
    parties       TEXT NOT NULL,
    first_seen_at INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    hits          INTEGER NOT NULL,
    warned_at     INTEGER
);
