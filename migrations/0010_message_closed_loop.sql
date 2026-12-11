-- ============================================================
-- schema 0010 —— 消息的「闭环」与「线程」
--
-- 旧模型只有 status（pending/acknowledged/resolved/closed），而 acknowledged
-- 只表示「我念过这条」。念过 ≠ 办完：收件人看到了、准备回、上下文被压缩或
-- 进程崩了 —— 游标已经推进，这条再也不会出现，事却没办，账本上没有任何痕迹。
-- 这是「用户被迫在中间传话」的机械原因。
--
-- closed_at        真正结案的时刻（resolve / decline / close）。NULL = 还没结案。
--                  「欠条」判定：to_agent 是我，且 closed_at / replied_at 都为空。
--                  「等待」判定：from_agent 是我，条件同上。
--                  回复即算这一轮闭环（replied_at 有值），所以来回讨论不会
--                  被算成欠账；但只有显式结案才写 closed_at，历史统计不失真。
-- decline_reason   明确拒绝的原因。沉默是最坏的沟通状态 —— 发件人分不清
--                  「没看到」「在忙」「不同意」。让拒绝比沉默更便宜。
-- expects          发问时用一句话说明「我要你回什么」。来回三轮多半是因为
--                  第一轮就没说清要什么。
-- root_id          线程根。回复链聚成一条，收件箱才不会把一件事拆成十三条念。
-- ============================================================

ALTER TABLE messages ADD COLUMN closed_at      INTEGER;
ALTER TABLE messages ADD COLUMN decline_reason TEXT;
ALTER TABLE messages ADD COLUMN expects        TEXT;
ALTER TABLE messages ADD COLUMN root_id        TEXT;

CREATE INDEX idx_messages_root ON messages(root_id);

-- 已经结案的老行补上结案时间：这列是给程序判定用的，不能留坑
UPDATE messages
   SET closed_at = COALESCE(replied_at, created_at)
 WHERE status IN ('resolved', 'closed');

-- 老线程补线程根。这些库里的回复链基本都是一问一答，修一层就够；
-- 更深的链会各自成组，只影响历史摘要，不影响新数据 —— 新消息在插入时定死 root_id。
UPDATE messages
   SET root_id = COALESCE((SELECT p.root_id FROM messages p WHERE p.id = messages.parent_id),
                          parent_id,
                          id)
 WHERE root_id IS NULL;
