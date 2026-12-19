//! Verifies backup API key and per-key concurrency persistence for BYOK models.
#[path = "support/fixtures.rs"]
mod fixtures;

use cursor_server::{
    model::{model_hash, ModelConfig, ModelConfigInput, ModelType, OPENAI_CHAT_ENDPOINT},
    Error,
};
use fixtures::temp_store;

fn model_input(model_id: &str) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: model_id.into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://provider.example/v1".into(),
        use_full_url: false,
        api_key: "primary-key".into(),
        backup_api_keys: None,
        max_concurrency_per_key: None,
        tooltip_data: model_id.into(),
        model_id: model_id.into(),
        reasoning_effort: None,
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: serde_json::json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
        auto_disable: None,
    }
}

fn backup_keys(model: &ModelConfig) -> Vec<&str> {
    model.backup_api_keys().iter().map(String::as_str).collect()
}

#[tokio::test]
async fn backup_keys_are_trimmed_deduplicated_and_exclude_the_primary_key() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec![
        " backup-a ".into(),
        "backup-a".into(),
        String::new(),
        "primary-key".into(),
        "backup-b".into(),
    ]);
    input.max_concurrency_per_key = Some(4);

    let model = store.create_model(&input).await.unwrap();

    assert_eq!(backup_keys(&model), vec!["backup-a", "backup-b"]);
    assert_eq!(model.max_concurrency_per_key, 4);
}

#[tokio::test]
async fn backup_keys_are_limited_to_sixteen_entries() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some((0..16).map(|index| format!("key-{index}")).collect());
    let model = store.create_model(&input).await.unwrap();
    assert_eq!(model.backup_api_keys().len(), 16);

    let mut too_many = model_input("other");
    too_many.backup_api_keys = Some((0..17).map(|index| format!("key-{index}")).collect());
    let error = store.create_model(&too_many).await.unwrap_err();
    assert!(matches!(error, Error::Config(_)));
}

#[tokio::test]
async fn backup_keys_are_limited_to_4096_bytes_each() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["a".repeat(4096)]);
    let model = store.create_model(&input).await.unwrap();
    assert_eq!(model.backup_api_keys()[0].len(), 4096);

    let mut too_long = model_input("other");
    too_long.backup_api_keys = Some(vec!["a".repeat(4097)]);
    let error = store.create_model(&too_long).await.unwrap_err();
    assert!(matches!(error, Error::Config(_)));
}

#[tokio::test]
async fn serialization_and_debug_expose_the_count_without_backup_values() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["backup-secret".into()]);
    input.max_concurrency_per_key = Some(2);

    let model = store.create_model(&input).await.unwrap();
    let json = serde_json::to_value(&model).unwrap();

    assert_eq!(json["backup_api_key_count"], serde_json::json!(1));
    assert_eq!(json["max_concurrency_per_key"], serde_json::json!(2));
    assert!(json.get("backup_api_keys").is_none());
    assert!(!json.to_string().contains("backup-secret"));

    let debug = format!("{model:?}");
    assert!(!debug.contains("backup-secret"));
}

#[tokio::test]
async fn editing_backup_keys_does_not_change_model_hash() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["first".into()]);
    input.max_concurrency_per_key = Some(4);
    assert_eq!(
        model_hash(&input).unwrap(),
        model_hash(&model_input("model")).unwrap()
    );
    let created = store.create_model(&input).await.unwrap();

    let mut edit = model_input("model");
    edit.backup_api_keys = Some(vec!["second".into()]);
    edit.max_concurrency_per_key = Some(8);
    let updated = store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap();

    assert_eq!(updated.model_hash, created.model_hash);
    assert_eq!(backup_keys(&updated), vec!["second"]);
    assert_eq!(updated.max_concurrency_per_key, 8);
}

#[tokio::test]
async fn same_endpoint_rename_preserves_backup_keys_and_limit() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["first".into()]);
    input.max_concurrency_per_key = Some(3);
    let created = store.create_model(&input).await.unwrap();

    let mut edit = model_input("model");
    edit.display_name = "Renamed".into();
    edit.tooltip_data = "Renamed".into();
    let updated = store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap();

    assert_eq!(backup_keys(&updated), vec!["first"]);
    assert_eq!(updated.max_concurrency_per_key, 3);
}

#[tokio::test]
async fn endpoint_change_rejects_implicit_backup_key_reuse() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["first".into()]);
    let created = store.create_model(&input).await.unwrap();

    let mut edit = model_input("model");
    edit.base_url = "https://other.example/v1".into();
    let message = match store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap_err()
    {
        Error::Config(message) => message,
        other => panic!("expected a configuration error, got {other:?}"),
    };
    assert!(message.contains("backup_api_keys"));

    let unchanged = store.model(&created.model_hash).await.unwrap().unwrap();
    assert_eq!(backup_keys(&unchanged), vec!["first"]);
}

#[tokio::test]
async fn explicit_empty_list_clears_backup_keys_when_endpoint_changes() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["first".into()]);
    let created = store.create_model(&input).await.unwrap();

    let mut edit = model_input("model");
    edit.base_url = "https://other.example/v1".into();
    edit.backup_api_keys = Some(Vec::new());
    let updated = store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap();

    assert!(updated.backup_api_keys().is_empty());
}

#[tokio::test]
async fn max_concurrency_per_key_round_trips_and_rejects_out_of_range() {
    let (_directory, store) = temp_store().await;
    let created = store.create_model(&model_input("model")).await.unwrap();
    assert_eq!(created.max_concurrency_per_key, 0);

    let mut edit = model_input("model");
    edit.max_concurrency_per_key = Some(1024);
    let updated = store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap();
    assert_eq!(updated.max_concurrency_per_key, 1024);

    edit.max_concurrency_per_key = Some(1025);
    let error = store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Config(_)));
}

#[tokio::test]
async fn rotating_the_primary_key_removes_it_from_preserved_backup_keys() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["secondary".into()]);
    let created = store.create_model(&input).await.unwrap();

    let mut edit = model_input("model");
    edit.api_key = "secondary".into();
    let updated = store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap();

    assert!(updated.backup_api_keys().is_empty());
}

#[tokio::test]
async fn invalid_backup_keys_are_rejected_without_echoing_the_value() {
    let (_directory, store) = temp_store().await;
    let mut input = model_input("model");
    input.backup_api_keys = Some(vec!["bad\nkey".into()]);

    let message = match store.create_model(&input).await.unwrap_err() {
        Error::Config(message) => message,
        other => panic!("expected a configuration error, got {other:?}"),
    };
    assert!(!message.contains("bad"));
}

#[tokio::test]
async fn protected_configuration_reopens_and_masked_edits_keep_real_credentials() {
    let (dir, store) = temp_store().await;
    let mut input = model_input("secret-test");
    input.base_url = "https://provider.example/v1?token=query-secret".into();
    input.custom_headers_enabled = true;
    input.custom_headers = serde_json::json!({"X-Private": "header-secret"});
    input.backup_api_keys = Some(vec!["backup-secret".into(), "last-secret".into()]);
    let model = store.create_model(&input).await.unwrap();
    let public = serde_json::to_string(&model).unwrap();
    let file = std::fs::read_to_string(dir.path().join("models.json")).unwrap();
    for secret in [
        "query-secret",
        "header-secret",
        "primary-key",
        "backup-secret",
        "last-secret",
    ] {
        assert!(
            !public.contains(secret)
                && !file.contains(secret)
                && !format!("{model:?}").contains(secret)
        );
    }
    let mut edit: ModelConfigInput = serde_json::from_str(&public).unwrap();
    edit.tooltip_data = "edited".into();
    let saved = store.update_model(&model.model_hash, &edit).await.unwrap();
    assert_eq!(saved.model_hash, model.model_hash);
    store.pool().close().await;
    let url = format!("sqlite://{}", dir.path().join("test.db").display());
    let reopened = cursor_server::store::Store::connect(&url).await.unwrap();
    let actual = reopened.model(&model.model_hash).await.unwrap().unwrap();
    assert_eq!(actual.api_key, input.api_key);
    assert_eq!(actual.base_url, input.base_url);
    assert_eq!(actual.custom_headers, input.custom_headers);
    assert_eq!(backup_keys(&actual), vec!["backup-secret", "last-secret"]);
    assert_eq!(actual.tooltip_data, "edited");
    std::fs::write(dir.path().join("models.json"), "broken").unwrap();
    assert!(reopened.delete_model(&model.model_hash).await.is_err());
    assert!(reopened.model(&model.model_hash).await.unwrap().is_some());
    assert!(cursor_server::store::Store::connect(&url).await.is_err());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("models.json")).unwrap(),
        "broken"
    );
}

#[tokio::test]
async fn upgrade_rejects_an_unrelated_file_then_preserves_the_legacy_snapshot_once() {
    use cursor_server::store::Store;
    use sqlx::migrate::Migrator;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("legacy.db");
    let url = format!("sqlite://{}", db.display());
    let pool = sqlx::SqlitePool::connect(&format!("{url}?mode=rwc"))
        .await
        .unwrap();
    static ALL: Migrator = sqlx::migrate!("./migrations");
    let before = Migrator {
        migrations: std::borrow::Cow::Owned(
            // Production initializes with normalized LF migrations even on mixed
            // Windows checkouts; mimic that checksum policy in the fixture.
            ALL.iter()
                .filter(|m| m.version < 15)
                .map(|m| {
                    sqlx::migrate::Migration::new(
                        m.version,
                        m.description.clone(),
                        m.migration_type,
                        std::borrow::Cow::Owned(m.sql.replace("\r\n", "\n")),
                        m.no_tx,
                    )
                })
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    before.run(&pool).await.unwrap();
    sqlx::query(r#"INSERT INTO model_configs(model_hash,sort_order,display_name,model_type,base_url,use_full_url,api_key,tooltip_data,model_id,backup_api_keys_json,max_concurrency_per_key,enabled,auto_disable,disabled_reason,disabled_at_ms,created_at_ms,updated_at_ms) VALUES ('stable-id', 7,'Legacy','gemini','https://gateway.test/path?key=secret-query',1,'legacy-primary','note','gemini-model','["legacy-backup"]',4,0,1,'invalid_api_key',11,10,12)"#).execute(&pool).await.unwrap();
    pool.close().await;
    let file = dir.path().join("models.json");
    std::fs::write(&file, "unrelated").unwrap();
    assert!(matches!(Store::connect(&url).await, Err(Error::Config(_))));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "unrelated");
    std::fs::remove_file(&file).unwrap();
    let store = Store::connect(&url).await.unwrap();
    let m = store.model("stable-id").await.unwrap().unwrap();
    assert_eq!(m.api_key, "legacy-primary");
    assert_eq!(backup_keys(&m), ["legacy-backup"]);
    assert_eq!(
        (
            m.sort_order,
            m.max_concurrency_per_key,
            m.created_at_ms,
            m.updated_at_ms
        ),
        (7, 4, 10, 12)
    );
    assert!(!m.enabled && m.auto_disable && m.use_full_url);
    assert_eq!(m.disabled_at_ms, Some(11));
    assert_eq!(m.disabled_reason.as_deref(), Some("invalid_api_key"));
    assert_eq!(
        m.request_url().unwrap(),
        "https://gateway.test/path?key=secret-query"
    );
    assert!(!std::fs::read_to_string(&file)
        .unwrap()
        .contains("secret-query"));
    let legacy: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name = 'model_configs'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(legacy, 0);
    sqlx::query("INSERT INTO model_credentials(id,secret_json) VALUES ('interrupted','{}')")
        .execute(store.pool())
        .await
        .unwrap();
    store.pool().close().await;
    let store = Store::connect(&url).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM model_credentials")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    std::fs::remove_file(&file).unwrap();
    assert!(Store::connect(&url).await.is_err());
    assert!(!file.exists());
}
