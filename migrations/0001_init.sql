-- ============================================================
-- schema 0001 —— Agent Team CLI V1 初始表结构
-- 版本号记录在 PRAGMA user_version，不依赖业务表
-- 时间统一为 UTC Unix 秒（INTEGER）
-- ============================================================

-- 项目：单行表
CREATE TABLE projects (
    id                TEXT    PRIMARY KEY,
    name              TEXT    NOT NULL,
    root_path         TEXT    NOT NULL,
    created_at        INTEGER NOT NULL,
    protocol_version  TEXT    NOT NULL DEFAULT '1'
);

-- Agent 身份
CREATE TABLE agents (
    id            TEXT    PRIMARY KEY,
    name          TEXT    NOT NULL,
    role          TEXT,
    capabilities  TEXT    NOT NULL DEFAULT '[]',
    status        TEXT    NOT NULL DEFAULT 'idle'
                          CHECK (status IN ('idle', 'working', 'blocked', 'waiting', 'offline')),
    token_hash    TEXT    NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    created_at    INTEGER NOT NULL
);

CREATE UNIQUE INDEX idx_agents_name  ON agents(name);
CREATE UNIQUE INDEX idx_agents_token ON agents(token_hash);

-- 任务
CREATE TABLE tasks (
    id                   TEXT    PRIMARY KEY,
    code                 TEXT    NOT NULL,
    parent_id            TEXT    REFERENCES tasks(id) ON DELETE SET NULL,
    title                TEXT    NOT NULL,
    description          TEXT    NOT NULL DEFAULT '',
    role                 TEXT,
    assignee             TEXT    REFERENCES agents(id) ON DELETE SET NULL,
    priority             TEXT    NOT NULL DEFAULT 'normal'
                                 CHECK (priority IN ('low', 'normal', 'high', 'urgent')),
    status               TEXT    NOT NULL DEFAULT 'available'
                                 CHECK (status IN ('available', 'claimed', 'in_progress',
                                                   'blocked', 'submitted', 'reviewing',
                                                   'completed', 'cancelled')),
    acceptance_criteria  TEXT    NOT NULL DEFAULT '[]',
    block_reason         TEXT,
    created_by           TEXT    NOT NULL,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL,
    submitted_at         INTEGER,
    completed_at         INTEGER
);

CREATE UNIQUE INDEX idx_tasks_code            ON tasks(code);
CREATE INDEX        idx_tasks_status_priority ON tasks(status, priority);
CREATE INDEX        idx_tasks_assignee_status ON tasks(assignee, status);
CREATE INDEX        idx_tasks_parent          ON tasks(parent_id);

-- 任务依赖
CREATE TABLE task_dependencies (
    task_id          TEXT    NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    depends_on       TEXT    NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    dependency_type  TEXT    NOT NULL DEFAULT 'hard'
                             CHECK (dependency_type IN ('hard', 'soft', 'interface')),
    created_at       INTEGER NOT NULL,
    PRIMARY KEY (task_id, depends_on),
    CHECK (task_id <> depends_on)
);

CREATE INDEX idx_deps_depends_on ON task_dependencies(depends_on);

-- 消息（一对一）
CREATE TABLE messages (
    id          TEXT    PRIMARY KEY,
    code        TEXT    NOT NULL,
    from_agent  TEXT    NOT NULL REFERENCES agents(id),
    to_agent    TEXT    NOT NULL REFERENCES agents(id),
    task_id     TEXT    REFERENCES tasks(id) ON DELETE SET NULL,
    type        TEXT    NOT NULL
                        CHECK (type IN ('request', 'question', 'response', 'notification',
                                        'blocker', 'handoff', 'review')),
    subject     TEXT    NOT NULL DEFAULT '',
    body        TEXT    NOT NULL DEFAULT '',
    status      TEXT    NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending', 'acknowledged', 'resolved', 'closed')),
    parent_id   TEXT    REFERENCES messages(id) ON DELETE SET NULL,
    created_at  INTEGER NOT NULL,
    replied_at  INTEGER
);

CREATE UNIQUE INDEX idx_messages_code        ON messages(code);
CREATE INDEX        idx_messages_to_status   ON messages(to_agent, status);
CREATE INDEX        idx_messages_from        ON messages(from_agent);
CREATE INDEX        idx_messages_task        ON messages(task_id);

-- 决策
CREATE TABLE decisions (
    id          TEXT    PRIMARY KEY,
    title       TEXT    NOT NULL,
    content     TEXT    NOT NULL DEFAULT '',
    status      TEXT    NOT NULL DEFAULT 'proposed'
                        CHECK (status IN ('proposed', 'accepted', 'rejected', 'superseded')),
    version     INTEGER NOT NULL DEFAULT 1,
    supersedes  TEXT    REFERENCES decisions(id) ON DELETE SET NULL,
    scope       TEXT    NOT NULL DEFAULT 'global',
    created_by  TEXT    NOT NULL,
    created_at  INTEGER NOT NULL
);

CREATE INDEX idx_decisions_status ON decisions(status);
CREATE INDEX idx_decisions_scope  ON decisions(scope);

-- 事件（追加式，不可改不可删）
CREATE TABLE events (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    event_uuid   TEXT    NOT NULL UNIQUE,
    type         TEXT    NOT NULL,
    actor        TEXT    NOT NULL,
    entity_type  TEXT    NOT NULL,
    entity_id    TEXT    NOT NULL,
    payload      TEXT    NOT NULL DEFAULT '{}',
    created_at   INTEGER NOT NULL
);

CREATE INDEX idx_events_type_id   ON events(type, id);
CREATE INDEX idx_events_entity    ON events(entity_type, entity_id);
CREATE INDEX idx_events_created   ON events(created_at);

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events is append-only');
END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events is append-only');
END;

-- 通知
CREATE TABLE notifications (
    id               TEXT    PRIMARY KEY,
    event_id         INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    recipient        TEXT    NOT NULL REFERENCES agents(id),
    status           TEXT    NOT NULL DEFAULT 'pending'
                             CHECK (status IN ('pending', 'acknowledged', 'resolved')),
    created_at       INTEGER NOT NULL,
    acknowledged_at  INTEGER
);

CREATE INDEX idx_notifications_recipient ON notifications(recipient, status);
CREATE INDEX idx_notifications_event     ON notifications(event_id);

-- 事件读取游标（wait 的基础，"读到哪"）
CREATE TABLE agent_event_cursors (
    agent_id       TEXT    PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
    last_event_id  INTEGER NOT NULL DEFAULT 0,
    updated_at     INTEGER NOT NULL
);

-- 幂等表（写命令的 request_id）
CREATE TABLE idempotency (
    actor        TEXT    NOT NULL,
    request_id   TEXT    NOT NULL,
    command      TEXT    NOT NULL,
    result_json  TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (actor, request_id)
);

CREATE INDEX idx_idempotency_created ON idempotency(created_at);

-- 人类可读号发号器：TASK-001 / MSG-001
CREATE TABLE counters (
    name   TEXT    PRIMARY KEY,
    value  INTEGER NOT NULL DEFAULT 0
);

INSERT INTO counters (name, value) VALUES ('task', 0), ('message', 0), ('decision', 0);