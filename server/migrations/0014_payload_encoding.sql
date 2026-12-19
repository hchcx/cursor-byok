-- Keep existing TEXT values in place instead of copying the entire history.
-- SQLite stores bound BLOBs unchanged even in a column with TEXT affinity.
ALTER TABLE llm_call_requests RENAME COLUMN headers_json TO headers_data;
ALTER TABLE llm_call_requests RENAME COLUMN body_json TO body_data;
ALTER TABLE llm_call_requests ADD COLUMN headers_encoding TEXT NOT NULL DEFAULT 'raw'
    CHECK (headers_encoding IN ('raw', 'gzip'));
ALTER TABLE llm_call_requests ADD COLUMN body_encoding TEXT NOT NULL DEFAULT 'raw'
    CHECK (body_encoding IN ('raw', 'gzip'));
ALTER TABLE llm_call_response_chunks ADD COLUMN encoding TEXT NOT NULL DEFAULT 'raw'
    CHECK (encoding IN ('raw', 'gzip'));
ALTER TABLE blobs ADD COLUMN encoding TEXT NOT NULL DEFAULT 'raw'
    CHECK (encoding IN ('raw', 'gzip'));
