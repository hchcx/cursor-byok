-- 备用 API 密钥以 JSON 字符串数组整体保存在模型行上;主密钥仍存放在 api_key。
-- max_concurrency_per_key = 0 表示不限制每把密钥的并发。
ALTER TABLE model_configs ADD COLUMN backup_api_keys_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE model_configs ADD COLUMN max_concurrency_per_key INTEGER NOT NULL DEFAULT 0
    CHECK(max_concurrency_per_key >= 0 AND max_concurrency_per_key <= 1024);
