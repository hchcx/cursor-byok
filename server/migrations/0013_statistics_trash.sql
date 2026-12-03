-- 回收站:从统计数据中移出的行先落在这里,由用户确认后再彻底删除。
-- 结构与源表完全一致,便于用 SELECT * 双向搬迁;排序沿用各自的时间列。
CREATE TABLE IF NOT EXISTS trashed_llm_calls AS
SELECT * FROM llm_calls WHERE 0;

CREATE TABLE IF NOT EXISTS trashed_cursor_run_traces AS
SELECT * FROM cursor_run_traces WHERE 0;
