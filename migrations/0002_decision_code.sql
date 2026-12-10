-- 决策编号：DEC-001
-- V1 初版遗漏了 code 列，靠 rowid 排序对 Agent 不友好
ALTER TABLE decisions ADD COLUMN code TEXT;

UPDATE decisions SET code = 'DEC-' || printf('%03d', rowid) WHERE code IS NULL;

CREATE UNIQUE INDEX idx_decisions_code ON decisions(code);

UPDATE counters SET value = (SELECT COALESCE(MAX(rowid), 0) FROM decisions) WHERE name = 'decision';