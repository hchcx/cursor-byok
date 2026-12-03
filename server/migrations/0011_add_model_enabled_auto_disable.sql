-- 模型默认启用；自动停用选项默认关闭，只有用户在模型设置中主动开启后才会生效。
-- disabled_reason 保存结构化的停用原因，便于管理界面本地化展示并支持重新启用。
ALTER TABLE model_configs ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1
    CHECK(enabled IN (0, 1));
ALTER TABLE model_configs ADD COLUMN auto_disable INTEGER NOT NULL DEFAULT 0
    CHECK(auto_disable IN (0, 1));
ALTER TABLE model_configs ADD COLUMN disabled_reason TEXT;
ALTER TABLE model_configs ADD COLUMN disabled_at_ms INTEGER;
