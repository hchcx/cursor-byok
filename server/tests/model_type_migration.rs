//! Verifies migration 0012 rebuilds `model_configs` to allow the native Gemini
//! model type without losing existing models or detaching historical calls.
//!
//! SQLite cannot widen a CHECK constraint in place, so 0012 copies the table
//! through a rebuild. This test seeds the exact 0001..0011 shape, applies 0012,
//! and asserts every model column, the `llm_calls` association, the foreign-key
//! graph, and the supporting index survive the rebuild.
use std::borrow::Cow;

use sqlx::{
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Row, SqlitePool,
};

static ALL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

/// Builds a single-connection pool migrated through the first `through`
/// embedded migrations, matching the pre-upgrade database an installed build
/// would already have.
async fn pool_through(through: usize) -> (tempfile::TempDir, SqlitePool) {
    let directory = tempfile::tempdir().unwrap();
    let database_path = directory.path().join("model-type-upgrade.db");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&database_path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
    Migrator {
        migrations: Cow::Owned(ALL_MIGRATIONS.iter().take(through).cloned().collect()),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    (directory, pool)
}

async fn insert_model(pool: &SqlitePool, model_hash: &str, model_type: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO model_configs (
            model_hash, sort_order, display_name, model_type, base_url, use_full_url, api_key,
            tooltip_data, model_id, reasoning_effort, openai_endpoint,
            openai_extra_params_enabled, openai_extra_params_json,
            custom_headers_enabled, custom_headers_json,
            anthropic_extra_params_enabled, anthropic_extra_params_json,
            context_window_tokens, max_completion_tokens, anthropic_max_tokens,
            anthropic_thinking_effort, thinking_budget_tokens,
            created_at_ms, updated_at_ms, group_name, backup_api_keys_json,
            max_concurrency_per_key, enabled, auto_disable, disabled_reason, disabled_at_ms
         ) VALUES (
            ?, 7, 'Legacy', ?, 'https://provider.example/v1', 1, 'primary-key',
            'tooltip', 'upstream-model', 'high', '/v1/chat/completions',
            1, '{\"openai\":true}',
            1, '{\"x-header\":\"y\"}',
            1, '{\"anthropic\":true}',
            100000, 4096, 8192,
            'high', 2048,
            111, 222, 'Group', '[\"backup-1\",\"backup-2\"]',
            8, 1, 1, 'model_not_found', 333
         )",
    )
    .bind(model_hash)
    .bind(model_type)
    .execute(pool)
    .await
    .map(|_| ())
}

async fn insert_llm_call(pool: &SqlitePool, model_hash: &str) {
    sqlx::query(
        "INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
            provider_url, request_type, request_url, model_id, display_name, status,
            finish_reason, created_at_ms, message_count, tool_count, detailed,
            reasoning_effort, fast
         ) VALUES (
            'call-1', 'run-1', 'conversation-1', 0, ?, 'openai',
            'https://provider.example/v1/chat/completions', 'openai_chat',
            'https://provider.example/v1/chat/completions', 'upstream-model', 'Legacy',
            'completed', 'stop', 500, 2, 1, 1, 'high', 1
         )",
    )
    .bind(model_hash)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO llm_call_requests (call_id, headers_json, body_json, byte_count)
         VALUES ('call-1', '{}', '{}', 2)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO llm_call_response_chunks (call_id, seq, received_offset_ms, data, byte_count)
         VALUES ('call-1', 0, 5, X'00FF', 2)",
    )
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn gemini_model_type_is_rejected_before_migration_0012() {
    let (_directory, pool) = pool_through(11).await;

    let error = insert_model(&pool, "gemini-model", "gemini")
        .await
        .unwrap_err();

    assert!(
        error.to_string().to_ascii_lowercase().contains("check"),
        "the pre-0012 CHECK constraint must reject the Gemini model type: {error}"
    );
}

#[tokio::test]
async fn migration_0012_preserves_models_and_llm_calls_while_allowing_gemini() {
    let (_directory, pool) = pool_through(11).await;
    insert_model(&pool, "legacy-model", "openai").await.unwrap();
    insert_llm_call(&pool, "legacy-model").await;

    ALL_MIGRATIONS.run(&pool).await.unwrap();

    let model_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_configs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        model_count, 1,
        "the rebuild must keep every existing model row"
    );

    // Every column added by 0008/0010/0011 must survive the table rebuild.
    type MigratedModelRow = (
        String,
        Option<String>,
        String,
        i64,
        i64,
        i64,
        Option<String>,
        Option<i64>,
        i64,
        i64,
        String,
    );
    let model: MigratedModelRow = sqlx::query_as(
        "SELECT model_type, group_name, backup_api_keys_json, max_concurrency_per_key,
                enabled, auto_disable, disabled_reason, disabled_at_ms, sort_order,
                use_full_url, tooltip_data
         FROM model_configs WHERE model_hash = 'legacy-model'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        model,
        (
            "openai".to_owned(),
            Some("Group".to_owned()),
            "[\"backup-1\",\"backup-2\"]".to_owned(),
            8,
            1,
            1,
            Some("model_not_found".to_owned()),
            Some(333),
            7,
            1,
            "tooltip".to_owned(),
        )
    );

    // Historical calls stay associated with the rebuilt model row.
    let call: (String, String, Option<String>, i64) = sqlx::query_as(
        "SELECT model_hash, status, finish_reason, fast FROM llm_calls WHERE call_id = 'call-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        call,
        (
            "legacy-model".to_owned(),
            "completed".to_owned(),
            Some("stop".to_owned()),
            1
        )
    );
    let request_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM llm_call_requests WHERE call_id = 'call-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(request_count, 1);
    let chunk_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM llm_call_response_chunks WHERE call_id = 'call-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(chunk_count, 1);

    let violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(
        violations.is_empty(),
        "the rebuild must not introduce foreign-key violations"
    );

    let llm_call_foreign_keys = sqlx::query("PRAGMA foreign_key_list(llm_calls)")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(
        llm_call_foreign_keys
            .iter()
            .all(|row| row.try_get::<String, _>("table").unwrap() != "model_configs"),
        "llm_calls must stay detached from model_configs after 0007"
    );

    // The widened CHECK now accepts a native Gemini model.
    insert_model(&pool, "gemini-model", "gemini").await.unwrap();
    let gemini_type: String = sqlx::query_scalar(
        "SELECT model_type FROM model_configs WHERE model_hash = 'gemini-model'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(gemini_type, "gemini");

    let index_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'model_configs_sort'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        index_count, 1,
        "the rebuilt table must restore model_configs_sort"
    );

    let error = insert_model(&pool, "invalid-model", "bogus")
        .await
        .unwrap_err();
    assert!(
        error.to_string().to_ascii_lowercase().contains("check"),
        "the rebuilt CHECK constraint must still reject unknown model types: {error}"
    );
}
