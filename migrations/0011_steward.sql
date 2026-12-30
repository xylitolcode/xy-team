-- ============================================================
-- schema 0011 —— 项目主理人
--
-- 为什么要有主理人：多个 Agent 互相派活时，任务图的「边」谁都能画。
-- A 等 B 的产物、B 又在等 A 的产物，两边都在"努力"，没人报错，就那么耗着。
-- 加聊天、加催促治不好，只能给图收一个编排者：他能改派、能拆合、能断环。
--
-- 主理人不是门卫：
--   - Agent 之间照旧互派任务，没有新增审批
--   - 用户照旧直连干活的人，不必先过主理人
--   - 主理人不写代码、不审代码
-- 它只是那个「图上所有人都能看、只有他能改」的人。
--
-- steward_agent_id 存的是 id 而不是角色名。角色是自由字符串，
-- 两个 Agent 都能给自己写上 steward；一个 id 只能指一个人。
-- ============================================================

-- 主理人身份；NULL 表示还没任命（由 human 用 `team steward take` 起步）
ALTER TABLE projects ADD COLUMN steward_agent_id TEXT;

-- 当前目标：一句话「这阶段在做什么」+ 一句话「怎么算完」。
-- 它是编排的锚点：并行链越多，互等的组合就越多；
-- 一次只推进一个目标，死锁概率是乘法级下降，比任何检测算法都管用。
ALTER TABLE projects ADD COLUMN focus_text       TEXT;
ALTER TABLE projects ADD COLUMN focus_acceptance TEXT;
ALTER TABLE projects ADD COLUMN focus_set_by     TEXT;
ALTER TABLE projects ADD COLUMN focus_set_at     INTEGER;

-- 领取租约：有人领了卡就掉线、换了项目，卡还挂在他名下，别人不敢动。
-- 这类「持有并等待」光靠看依赖环是看不出来的，必须有超时。
-- lease_expires_at 为空 = 没有租约（未领取，或老数据未升级）。
ALTER TABLE tasks ADD COLUMN lease_expires_at INTEGER;
ALTER TABLE tasks ADD COLUMN heartbeat_at     INTEGER;

-- 扫描回收只查带着租约的行，索引按到期时间排
CREATE INDEX idx_tasks_lease ON tasks(lease_expires_at)
 WHERE lease_expires_at IS NOT NULL;

-- 租约时长按项目配置。NULL 表示用内置默认（20 分钟）。
-- 存在库里而不是 config.toml：回收判定发生在 tick 里，
-- 那里只有数据库连接，读文件路径会多一层"项目根在哪"的猜测。
ALTER TABLE projects ADD COLUMN claim_ttl_minutes INTEGER;

-- WIP 上限：一个人同时手里压着几张没做完的卡。
-- 并行链多了，一个人领一堆，每张都只推进 10%，
-- 于是所有人都在等别人的 90%——这是"死锁"最常见的伪装。
-- 上限逼着先把一件事做到能交付，再领下一张。NULL 用内置默认（3 张）。
ALTER TABLE projects ADD COLUMN max_active_tasks INTEGER;
