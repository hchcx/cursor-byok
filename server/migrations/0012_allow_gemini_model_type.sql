-- Gemini 成为一等模型类型后，旧的 CHECK(model_type IN ('openai','anthropic'))
-- 会拒绝新模型。SQLite 不支持修改 CHECK 约束，只能按 12 步法重建表。
-- 重建时逐列复制全部数据，保留 0008/0010/0011 追加的分组、备用密钥、
-- 启用/自动停用列及其默认值；llm_calls 在 0007 已移除指向本表的外键，
-- 历史调用记录不会受影响。
PRAGMA defer_foreign_keys = ON;

CREATE TABLE model_configs_new (
    model_hash TEXT PRIMARY KEY,
    sort_order INTEGER NOT NULL DEFAULT 0,
    display_name TEXT NOT NULL,
    model_type TEXT NOT NULL CHECK(model_type IN ('openai', 'anthropic', 'gemini')),
    base_url TEXT NOT NULL,
    use_full_url INTEGER NOT NULL DEFAULT 0 CHECK(use_full_url IN (0, 1)),
    api_key TEXT NOT NULL,
    tooltip_data TEXT NOT NULL,
    model_id TEXT NOT NULL,
    reasoning_effort TEXT,
    openai_endpoint TEXT NOT NULL DEFAULT '',
    openai_extra_params_enabled INTEGER NOT NULL DEFAULT 0 CHECK(openai_extra_params_enabled IN (0, 1)),
    openai_extra_params_json TEXT NOT NULL DEFAULT '{}',
    custom_headers_enabled INTEGER NOT NULL DEFAULT 0 CHECK(custom_headers_enabled IN (0, 1)),
    custom_headers_json TEXT NOT NULL DEFAULT '{}',
    anthropic_extra_params_enabled INTEGER NOT NULL DEFAULT 0 CHECK(anthropic_extra_params_enabled IN (0, 1)),
    anthropic_extra_params_json TEXT NOT NULL DEFAULT '{}',
    context_window_tokens INTEGER,
    max_completion_tokens INTEGER,
    anthropic_max_tokens INTEGER,
    anthropic_thinking_effort TEXT,
    thinking_budget_tokens INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    group_name TEXT,
    backup_api_keys_json TEXT NOT NULL DEFAULT '[]',
    max_concurrency_per_key INTEGER NOT NULL DEFAULT 0
        CHECK(max_concurrency_per_key >= 0 AND max_concurrency_per_key <= 1024),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0, 1)),
    auto_disable INTEGER NOT NULL DEFAULT 0 CHECK(auto_disable IN (0, 1)),
    disabled_reason TEXT,
    disabled_at_ms INTEGER
);

INSERT INTO model_configs_new (
    model_hash,
    sort_order,
    display_name,
    model_type,
    base_url,
    use_full_url,
    api_key,
    tooltip_data,
    model_id,
    reasoning_effort,
    openai_endpoint,
    openai_extra_params_enabled,
    openai_extra_params_json,
    custom_headers_enabled,
    custom_headers_json,
    anthropic_extra_params_enabled,
    anthropic_extra_params_json,
    context_window_tokens,
    max_completion_tokens,
    anthropic_max_tokens,
    anthropic_thinking_effort,
    thinking_budget_tokens,
    created_at_ms,
    updated_at_ms,
    group_name,
    backup_api_keys_json,
    max_concurrency_per_key,
    enabled,
    auto_disable,
    disabled_reason,
    disabled_at_ms
)
SELECT
    model_hash,
    sort_order,
    display_name,
    model_type,
    base_url,
    use_full_url,
    api_key,
    tooltip_data,
    model_id,
    reasoning_effort,
    openai_endpoint,
    openai_extra_params_enabled,
    openai_extra_params_json,
    custom_headers_enabled,
    custom_headers_json,
    anthropic_extra_params_enabled,
    anthropic_extra_params_json,
    context_window_tokens,
    max_completion_tokens,
    anthropic_max_tokens,
    anthropic_thinking_effort,
    thinking_budget_tokens,
    created_at_ms,
    updated_at_ms,
    group_name,
    backup_api_keys_json,
    max_concurrency_per_key,
    enabled,
    auto_disable,
    disabled_reason,
    disabled_at_ms
FROM model_configs;

DROP TABLE model_configs;
ALTER TABLE model_configs_new RENAME TO model_configs;

CREATE INDEX model_configs_sort ON model_configs(sort_order, display_name);
