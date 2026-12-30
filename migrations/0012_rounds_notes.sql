-- ============================================================
-- schema 0012 —— 任务续轮（append）与临时需求备注（note）
--
-- 两件事都在解决同一个毛病：任务卡被当成一次性的纸条。
--
-- 1) 续轮
--    活干完了，用户看了说"这里再改一下"。以前只能新建一张卡，
--    新卡跟原来那张的关系只存在于人的记忆里：为什么改、改了什么、
--    上一轮是谁做的，全散在聊天记录里。三轮之后没人说得清这张卡的历史。
--    改法：卡是"头部 + 若干轮"。round 1 是原始需求，事实冻结不再改写；
--    之后每次追加开一轮，各自的 what / 交回 / 收尾都记在 task_rounds 里。
--
-- 2) 备注
--    Agent 干活时用户顺口说的一句"顺便把那个也改了"，如果没人记下来，
--    它就消失了——用户以为说过，Agent 以为没说过。note 就是这句话的落点：
--    它挂在卡上、不改状态、不进依赖图，等主理人定性为
--    追加一轮 / 另开一张 / 不用管。
-- ============================================================

-- 当前是第几轮。老数据都是 1
ALTER TABLE tasks ADD COLUMN round INTEGER NOT NULL DEFAULT 1;

-- 每一轮一行。round 1 由建卡时写入，what 就是原始需求。
CREATE TABLE task_rounds (
    id         TEXT PRIMARY KEY,
    task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    round      INTEGER NOT NULL,
    -- 这一轮要做什么：round 1 是原始需求，之后是用户的追加要求
    what       TEXT NOT NULL,
    -- open 表示这一轮还没收尾；任务回到 available 时它就是 open 的
    status     TEXT NOT NULL DEFAULT 'open',
    opened_by  TEXT NOT NULL,
    opened_at  INTEGER NOT NULL,
    closed_at  INTEGER,
    closed_by  TEXT,
    UNIQUE (task_id, round)
);

CREATE INDEX idx_task_rounds_task ON task_rounds(task_id, round);

-- 临时需求备注。pending 等人定性，triaged 有结论了。
CREATE TABLE notes (
    id          TEXT PRIMARY KEY,
    task_id     TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    agent_id    TEXT NOT NULL,
    body        TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'pending',
    -- append（追加到这张卡）/ newtask（另开）/ ignore（不用管）
    verdict     TEXT,
    verdict_note TEXT,
    triaged_by  TEXT,
    triaged_at  INTEGER,
    created_at  INTEGER NOT NULL
);

CREATE INDEX idx_notes_status ON notes(status, created_at);
CREATE INDEX idx_notes_task ON notes(task_id, created_at);
