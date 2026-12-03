//! Verifies the native Gemini adapter is reachable end to end through the
//! provider router: one HTTP request, URL built from the configured model, and
//! the API key carried only in `x-goog-api-key`.
#[path = "support/fixtures.rs"]
mod fixtures;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::State,
    http::{header, HeaderMap, Method, Uri},
    response::IntoResponse,
    Router,
};
use cursor_server::{
    model::{
        ContentPart, ModelConfigInput, ModelInvocation, ModelRequest, ModelSpec, ModelType,
        ProjectedContent, ProjectedMessage, PromptSpec, Role,
    },
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::{FinishReason, ModelEvent, ModelKeyPool, Provider, ProviderRouter},
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// Two SSE events: a streamed text part, then a finished part with usage.
const UPSTREAM_SSE: &str = concat!(
    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hello\"}]}}]}\n\n",
    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\" world\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2,\"totalTokenCount\":5}}\n\n",
);

#[derive(Clone, Debug)]
struct CapturedRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<CapturedRequest>>>);

async fn gemini_upstream(
    State(captured): State<Captured>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    captured.0.lock().unwrap().push(CapturedRequest {
        method,
        uri,
        headers,
        body,
    });
    ([(header::CONTENT_TYPE, "text/event-stream")], UPSTREAM_SSE)
}

fn model_input() -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: "Gemini 3 Pro".into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://generativelanguage.googleapis.com".into(),
        use_full_url: false,
        api_key: "gemini-secret".into(),
        backup_api_keys: None,
        max_concurrency_per_key: None,
        tooltip_data: "test".into(),
        model_id: "gemini-3-pro-preview".into(),
        reasoning_effort: None,
        openai_endpoint: String::new(),
        openai_extra_params_enabled: false,
        openai_extra_params: json!({}),
        custom_headers_enabled: false,
        custom_headers: json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
        auto_disable: None,
    }
}

#[tokio::test]
async fn router_sends_one_gemini_request_with_the_key_header_only() {
    let (_directory, store) = fixtures::temp_store().await;
    let captured = Captured::default();
    let upstream = Router::new()
        .fallback(gemini_upstream)
        .with_state(captured.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut input = model_input();
    input.model_type = ModelType::Gemini;
    input.base_url = format!("http://127.0.0.1:{port}");
    input.reasoning_effort = Some("high".into());
    input.max_completion_tokens = Some(1234);
    let gemini = store.create_model(&input).await.unwrap();
    assert_eq!(
        gemini.provider_type(),
        cursor_server::model::ProviderType::Gemini
    );

    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();
    let provider = ProviderRouter::new(
        store.clone(),
        plugins,
        NetworkClients::new(store.clone()),
        ModelKeyPool::default(),
        Duration::from_secs(10),
        Duration::from_secs(10),
    );

    let invocation = ModelInvocation {
        call_id: "gemini-call".into(),
        run_id: "gemini-run".into(),
        conversation_id: "gemini-conversation".into(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: "be brief".into(),
                tools: Vec::new(),
            },
            model: ModelSpec::new(gemini.model_hash.clone()),
            history: vec![ProjectedMessage {
                message_id: "user-1".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: "hi".into() }]),
            }],
        },
    };

    let mut stream = provider.stream(invocation, CancellationToken::new());
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.expect("gemini provider event"));
    }

    let text: String = events
        .iter()
        .filter_map(|event| match event {
            ModelEvent::TextDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "hello world");
    assert_eq!(events.last(), Some(&ModelEvent::Done(FinishReason::Stop)));
    let usage = events
        .iter()
        .find_map(|event| match event {
            ModelEvent::Usage(usage) => Some(*usage),
            _ => None,
        })
        .expect("usage event");
    assert_eq!(usage.input_tokens, Some(3));
    assert_eq!(usage.output_tokens, Some(2));
    assert_eq!(usage.total_tokens, Some(5));

    let captured = captured.0.lock().unwrap();
    assert_eq!(
        captured.len(),
        1,
        "a Gemini stream must send exactly one HTTP request"
    );
    let request = &captured[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(
        request.uri.path(),
        "/v1beta/models/gemini-3-pro-preview:streamGenerateContent"
    );
    assert_eq!(request.uri.query(), Some("alt=sse"));
    assert_eq!(
        request
            .headers
            .get("x-goog-api-key")
            .and_then(|value| value.to_str().ok()),
        Some("gemini-secret")
    );
    assert!(!request.headers.contains_key(header::AUTHORIZATION));
    assert!(!request.headers.contains_key("x-api-key"));

    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(body["contents"][0]["parts"][0]["text"], "hi");
    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be brief");
    assert_eq!(body["generationConfig"]["maxOutputTokens"], json!(1234));
    assert_eq!(
        body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "HIGH"
    );
    assert_eq!(
        body["generationConfig"]["thinkingConfig"]["includeThoughts"],
        json!(true)
    );

    server.abort();
}
