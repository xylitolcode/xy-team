-- ============================================================
-- schema 0007 —— 消息带机器可读的结论（verdict）
--
-- review / response 类消息原来的结论只能写在 body 里，读的一方要靠自然语言
-- 理解「过了没有」。加一列枚举，审查闭环才能被程序判定：
--   approved            通过
--   changes_requested   要改
--   comment             只评论，不下结论
-- 只有带结论的消息才填，其余为 NULL。
-- ============================================================

ALTER TABLE messages ADD COLUMN verdict TEXT
    CHECK (verdict IS NULL OR verdict IN ('approved', 'changes_requested', 'comment'));
