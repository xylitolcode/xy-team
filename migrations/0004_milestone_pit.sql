-- ============================================================
-- schema 0004 —— 里程碑、子任务、审核方式、项目坑
-- 目标：给 Agent 一个"到此为止"的边界，别再无限拆任务
-- ============================================================

-- 里程碑：一组任务的边界。locked 之后这个范围里不再接受新卡与新子任务
CREATE TABLE milestones (
    id           TEXT    PRIMARY KEY,
    code         TEXT    NOT NULL,
    title        TEXT    NOT NULL,
    description  TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'open'
                         CHECK (status IN ('open', 'locked')),
    due_at       INTEGER,
    created_by   TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    locked_at    INTEGER,
    locked_by    TEXT
);

CREATE UNIQUE INDEX idx_milestones_code   ON milestones(code);
CREATE INDEX        idx_milestones_status ON milestones(status);

-- 任务：挂里程碑、审核方式、谁收的尾
-- parent_id 早就在表里，只是以前没人写；这次把"子任务"变成一等公民
ALTER TABLE tasks ADD COLUMN milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL;
ALTER TABLE tasks ADD COLUMN review_mode  TEXT NOT NULL DEFAULT 'cross'
                                          CHECK (review_mode IN ('cross', 'self', 'auto'));
ALTER TABLE tasks ADD COLUMN completed_by TEXT;

CREATE INDEX idx_tasks_milestone ON tasks(milestone_id);

-- 项目坑：所有 Agent 共享的踩坑记录，写入带作者，单条有字数上限（程序侧校验）
CREATE TABLE pits (
    id           TEXT    PRIMARY KEY,
    code         TEXT    NOT NULL,
    title        TEXT    NOT NULL,
    body         TEXT    NOT NULL DEFAULT '',
    tags         TEXT    NOT NULL DEFAULT '[]',
    task_id      TEXT    REFERENCES tasks(id) ON DELETE SET NULL,
    status       TEXT    NOT NULL DEFAULT 'open'
                         CHECK (status IN ('open', 'resolved')),
    created_by   TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    resolved_by  TEXT,
    resolved_at  INTEGER
);

CREATE UNIQUE INDEX idx_pits_code   ON pits(code);
CREATE INDEX        idx_pits_status ON pits(status);
CREATE INDEX        idx_pits_task   ON pits(task_id);

INSERT INTO counters (name, value) VALUES ('milestone', 0), ('pit', 0);