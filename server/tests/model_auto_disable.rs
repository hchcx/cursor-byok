//! Verifies deterministic model-test auto disable and the enable/disable contract.
#[path = "support/fake_provider.rs"]
mod fake_provider;
#[path = "support/fixtures.rs"]
mod fixtures;

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use cursor_server::{
    control,
    error::ProviderRejection,
    model::{ModelConfigInput, ModelType, OPENAI_CHAT_ENDPOINT},
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    store::Store,
    Error,
};
use tower::ServiceExt;

fn model_input(
    auto_disable: Option<bool>,
    backup_api_keys: Option<Vec<String>>,
) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: "Example".into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://provider.example/v1".into(),
        use_full_url: false,
        api_key: "primary-key".into(),
        backup_api_keys,
        max_concurrency_per_key: None,
        auto_disable,
        tooltip_data: "test".into(),
        model_id: "model".into(),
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
    }
}

async fn setup(
    auto_disable: Option<bool>,
    backup_api_keys: Option<Vec<String>>,
) -> (
    axum::Router,
    fake_provider::FakeProvider,
    Store,
    tempfile::TempDir,
    String,
) {
    let (directory, store) = fixtures::temp_store().await;
    let model = store
        .create_model(&model_input(auto_disable, backup_api_keys))
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime.clone(), "0.1.0".into()).unwrap();
    let provider = fake_provider::FakeProvider::default();
    let shared_provider = Arc::new(provider.clone());
    let control = control::ControlService::new(
        store.clone(),
        shared_provider,
        runtime,
        plugins,
        NetworkClients::new(store.clone()),
        "0.1.0".into(),
    )
    .unwrap();
    (
        control::api_router(control),
        provider,
        store,
        directory,
        model.model_hash,
    )
}

async fn run_test(router: axum::Router, model_hash: &str) -> StatusCode {
    router
        .oneshot(
            Request::post(format!("/__byok-api__/api/models/{model_hash}/test/test-1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

fn auth_rejection() -> Error {
    Error::ProviderRejected(ProviderRejection {
        status: 401,
        error_type: Some("invalid_request_error".into()),
        error_code: Some("invalid_api_key".into()),
        message: "OpenAI Chat 401 Unauthorized: invalid key".into(),
    })
}

fn model_not_found_rejection() -> Error {
    Error::ProviderRejected(ProviderRejection {
        status: 404,
        error_type: Some("invalid_request_error".into()),
        error_code: Some("model_not_found".into()),
        message: "OpenAI Chat 404 Not Found: model not found".into(),
    })
}

#[tokio::test]
async fn new_models_are_enabled_with_auto_disable_off_by_default() {
    let (_directory, store) = fixtures::temp_store().await;
    let model = store.create_model(&model_input(None, None)).await.unwrap();

    assert!(model.enabled);
    assert!(!model.auto_disable);
    assert_eq!(model.disabled_reason, None);
    assert_eq!(model.disabled_at_ms, None);
}

#[tokio::test]
async fn existing_rows_default_to_enabled_when_migration_0011_runs() {
    use std::borrow::Cow;

    use sqlx::{
        migrate::Migrator,
        sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };

    static ALL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

    let directory = tempfile::tempdir().unwrap();
    let database_path = directory.path().join("upgrade.db");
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
    let through_0010 = Migrator {
        migrations: Cow::Owned(ALL_MIGRATIONS.iter().take(10).cloned().collect()),
        ..Migrator::DEFAULT
    };
    through_0010.run(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO model_configs(
            model_hash, display_name, model_type, base_url, api_key, tooltip_data, model_id,
            created_at_ms, updated_at_ms
         ) VALUES ('old-model', 'Old', 'openai', 'https://provider.example/v1', 'key', 'old', 'model', 1, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();

    ALL_MIGRATIONS.run(&pool).await.unwrap();
    let row: (i64, i64, Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT enabled, auto_disable, disabled_reason, disabled_at_ms
         FROM model_configs WHERE model_hash = 'old-model'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row, (1, 0, None, None));
}

#[tokio::test]
async fn structured_auth_failure_disables_a_single_key_model() {
    let (router, provider, store, _directory, hash) = setup(Some(true), None).await;
    provider.push_error(auth_rejection());

    assert_eq!(run_test(router, &hash).await, StatusCode::BAD_GATEWAY);

    let model = store.model(&hash).await.unwrap().unwrap();
    assert!(!model.enabled);
    assert_eq!(model.disabled_reason.as_deref(), Some("invalid_api_key"));
    assert!(model.disabled_at_ms.is_some());
}

#[tokio::test]
async fn auto_disable_is_skipped_when_the_option_is_off() {
    let (router, provider, store, _directory, hash) = setup(None, None).await;
    provider.push_error(auth_rejection());

    assert_eq!(run_test(router, &hash).await, StatusCode::BAD_GATEWAY);

    let model = store.model(&hash).await.unwrap().unwrap();
    assert!(model.enabled);
}

#[tokio::test]
async fn backup_keys_prevent_auto_disable() {
    let (router, provider, store, _directory, hash) =
        setup(Some(true), Some(vec!["backup-key".into()])).await;
    provider.push_error(auth_rejection());

    assert_eq!(run_test(router, &hash).await, StatusCode::BAD_GATEWAY);

    let model = store.model(&hash).await.unwrap().unwrap();
    assert!(model.enabled);
}

#[tokio::test]
async fn rate_limits_timeouts_and_generic_errors_do_not_disable() {
    let (router, provider, store, _directory, hash) = setup(Some(true), None).await;
    let errors = [
        Error::ProviderRateLimited {
            message: "429 Too Many Requests".into(),
            retry_after: None,
        },
        Error::Provider("provider request timed out after 45 seconds".into()),
        Error::Provider("OpenAI Chat SSE parse error".into()),
        Error::Provider("OpenAI Chat 503 Service Unavailable: down".into()),
    ];

    for error in errors {
        provider.push_error(error);
        assert_eq!(
            run_test(router.clone(), &hash).await,
            StatusCode::BAD_GATEWAY
        );
        assert!(store.model(&hash).await.unwrap().unwrap().enabled);
    }
}

#[tokio::test]
async fn ambiguous_not_found_is_ignored_but_an_explicit_model_code_disables() {
    let (router, provider, store, _directory, hash) = setup(Some(true), None).await;

    provider.push_error(Error::ProviderRejected(ProviderRejection {
        status: 404,
        error_type: Some("not_found_error".into()),
        error_code: None,
        message: "Anthropic 404 Not Found: route not found".into(),
    }));
    assert_eq!(
        run_test(router.clone(), &hash).await,
        StatusCode::BAD_GATEWAY
    );
    assert!(store.model(&hash).await.unwrap().unwrap().enabled);

    provider.push_error(model_not_found_rejection());
    assert_eq!(run_test(router, &hash).await, StatusCode::BAD_GATEWAY);
    let model = store.model(&hash).await.unwrap().unwrap();
    assert!(!model.enabled);
    assert_eq!(model.disabled_reason.as_deref(), Some("model_not_found"));
}

#[tokio::test]
async fn a_stale_test_snapshot_cannot_override_a_user_edit() {
    let (_directory, store) = fixtures::temp_store().await;
    let created = store
        .create_model(&model_input(Some(true), None))
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let mut edit = model_input(Some(true), None);
    edit.display_name = "Renamed".into();
    let edited = store
        .update_model(&created.model_hash, &edit)
        .await
        .unwrap();

    // The stale snapshot (old hash + old timestamp) must not disable the
    // edited model, which now lives under the new hash.
    assert!(!store
        .disable_model_if_unchanged(
            &created.model_hash,
            created.updated_at_ms,
            "invalid_api_key"
        )
        .await
        .unwrap());
    assert!(
        store
            .model(&edited.model_hash)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );

    let current = store.model(&edited.model_hash).await.unwrap().unwrap();
    assert!(store
        .disable_model_if_unchanged(&edited.model_hash, current.updated_at_ms, "invalid_api_key")
        .await
        .unwrap());
    assert!(
        !store
            .model(&edited.model_hash)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
}

#[tokio::test]
async fn re_enabling_clears_the_disabled_state() {
    let (_directory, store) = fixtures::temp_store().await;
    let created = store
        .create_model(&model_input(Some(true), None))
        .await
        .unwrap();
    assert!(store
        .disable_model_if_unchanged(
            &created.model_hash,
            created.updated_at_ms,
            "model_not_found"
        )
        .await
        .unwrap());

    let enabled = store
        .set_model_enabled(&created.model_hash, true)
        .await
        .unwrap();
    assert!(enabled.enabled);
    assert_eq!(enabled.disabled_reason, None);
    assert_eq!(enabled.disabled_at_ms, None);
}

#[tokio::test]
async fn provider_api_discovers_locally_and_links_without_disclosing_credentials() {
    use axum::{body::to_bytes, http::HeaderMap, routing::get, Json};
    use serde_json::{json, Value};
    async fn call(router: &axum::Router, method: &str, path: &str, body: Value) -> Value {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(format!("/__byok-api__/api/{path}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{path}: {}",
            response.status()
        );
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        for secret in [
            "provider-primary",
            "provider-extra",
            "provider-backup",
            "primary-key",
        ] {
            assert!(!text.contains(secret));
        }
        serde_json::from_slice(&bytes).unwrap()
    }
    let (api, _, store, _directory, hash) = setup(Some(true), None).await;
    let upstream = axum::Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer provider-primary");
            assert_eq!(headers["x-gateway"], "provider-extra");
            Json(json!({"data":[{"id":"local-model"}]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let provider=call(&api,"POST","providers",json!({"name":"Local", "base_url":url,
        "api_key":"provider-primary","backup_api_keys":["provider-backup"],"custom_headers_enabled":true,
        "custom_headers":{"x-gateway":"provider-extra"}})).await;
    let id = provider["id"].as_str().unwrap();
    let count = call(
        &api,
        "POST",
        &format!("providers/{id}/test"),
        json!({"type":"openai"}),
    )
    .await;
    assert_eq!(count, 1);
    server.abort();
    let mut model = call(&api, "GET", "models", Value::Null).await[0].clone();
    model["provider_id"] = json!(id);
    let mut linked = call(&api, "PUT", &format!("models/{hash}"), model).await;
    assert_eq!(linked["provider_id"], id);
    assert_eq!(linked["backup_api_key_count"], 1);
    assert_eq!(
        store.model(&hash).await.unwrap().unwrap().api_key,
        "provider-primary"
    );
    linked["provider_id"] = Value::Null;
    let detached = call(&api, "PUT", &format!("models/{hash}"), linked).await;
    assert!(detached["provider_id"].is_null());
    assert_eq!(
        store.model(&hash).await.unwrap().unwrap().api_key,
        "primary-key"
    );
}
