-- Agent 的「上下班」：与 status 正交的两个维度。
--
-- status（idle / working / blocked / waiting / offline）回答「此刻在干什么」，
-- 是观测值，其中 offline 还是查询时按 last_seen 推导出来的；
-- off_duty_at 回答「这人现在接不接活」，是明确的意愿声明，NULL 表示在岗。
--
-- 为什么不合进 status 的 CHECK：
--   1) 一个人可以「下班」但手上还有没交的卡，status 仍是 working —— 两者不互斥；
--   2) 下班必须能带原因和时间（「今天收工」三小时前），status 是个短枚举，塞不下；
--   3) status 有推导值（offline），把声明混进推导维度，看板就分不清
--      「他真的说了下班」和「他只是没开窗口」。
--
-- 旧行一律视为在岗：升级不改变任何现有 Agent 的行为。
ALTER TABLE agents ADD COLUMN off_duty_at     INTEGER;
ALTER TABLE agents ADD COLUMN off_duty_reason TEXT;
