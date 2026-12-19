use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use futures_util::stream;
use prost::Message;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::{
    api::cursor,
    cursor::{
        prompting::{PromptAssets, PromptCompiler},
        protocol::{
            connect::{self, END_STREAM_FLAG},
            inference::{
                inference_content_part, inference_core_message, inference_stream_response,
                run_inference_client_message, run_inference_flag_value,
                run_inference_server_message, InferenceAgentTool, InferenceContentPart,
                InferenceContentParts, InferenceCoreMessage, InferenceImagePart,
                InferenceModelConfig, InferenceReasoningPart, InferenceRequestedModel,
                InferenceStreamRequest, InferenceTextPart, InferenceToolCall,
                InferenceToolResultContent, InferenceToolResultPart, RunInferenceCancelInvocation,
                RunInferenceClientMessage, RunInferenceCompressedRequest, RunInferenceFinishRun,
                RunInferenceInvokeModel, RunInferenceResolveSubagentModels, RunInferenceRunRequest,
                RunInferenceServerMessage, ASSISTANT_PART_REASONING, ASSISTANT_PART_TEXT,
                ASSISTANT_PART_TOOL_CALL, ENCODING_ZSTD, ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL,
                ROLE_USER,
            },
            proto::aiserver::v1 as ai,
        },
        transport::{TransportRegistry, TransportRoute},
    },
    model::{
        ContentPart, ModelConfigInput, ModelInvocation, ModelType, ProjectedContent,
        ProviderReplayState, Role, Usage,
    },
    network::NetworkClients,
    provider::{FinishReason, ModelEvent, Provider, ProviderStream},
    store::Store,
};

use super::{
    request::{build_model_invocation, ReplayStateCache},
    run_ready::{build_run_ready, resolve_model, resolve_subagent_models},
};

async fn test_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join("test.db").display());
    let store = Store::connect(&url).await.expect("connect sqlite");
    (dir, store)
}

fn sample_model_input(
    display_name: &str,
    model_id: &str,
    model_type: ModelType,
) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: display_name.into(),
        group_name: None,
        backup_api_keys: None,
        max_concurrency_per_key: None,
        auto_disable: None,
        model_type,
        base_url: "https://example.invalid/v1".into(),
        use_full_url: false,
        api_key: "test-key".into(),
        tooltip_data: "test model".into(),
        model_id: model_id.into(),
        reasoning_effort: Some("high".into()),
        openai_endpoint: if model_type == ModelType::OpenAi {
            "/v1/responses".into()
        } else {
            String::new()
        },
        openai_extra_params_enabled: false,
        openai_extra_params: json!({}),
        custom_headers_enabled: false,
        custom_headers: json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: json!({}),
        context_window_tokens: Some(256_000),
        max_completion_tokens: Some(16_384),
        anthropic_max_tokens: Some(16_384),
        anthropic_thinking_effort: Some("high".into()),
        thinking_budget_tokens: None,
    }
}

struct MockProvider {
    recorded: Arc<Mutex<Vec<ModelInvocation>>>,
    mode: MockMode,
}

#[derive(Clone)]
enum MockMode {
    RichTurn,
    SlowCancellable,
}

impl Provider for MockProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream {
        self.recorded.lock().expect("lock").push(invocation.clone());
        match self.mode {
            MockMode::RichTurn => {
                let events = vec![
                    Ok(ModelEvent::Start {
                        model_call_id: invocation.call_id,
                    }),
                    Ok(ModelEvent::ThinkingStart),
                    Ok(ModelEvent::ThinkingDelta("plan step".into())),
                    Ok(ModelEvent::ThinkingSignature("sig-abc".into())),
                    Ok(ModelEvent::ThinkingEnd),
                    Ok(ModelEvent::RedactedThinking("redacted-blob".into())),
                    Ok(ModelEvent::TextStart),
                    Ok(ModelEvent::TextDelta("Hello ".into())),
                    Ok(ModelEvent::TextDelta("world".into())),
                    Ok(ModelEvent::TextEnd),
                    Ok(ModelEvent::ToolCallStart {
                        index: 0,
                        call_id: "tc-1".into(),
                        name: "Read".into(),
                    }),
                    Ok(ModelEvent::ToolCallArgumentsDelta {
                        index: 0,
                        delta: "{\"path\":\"Cargo.toml\"}".into(),
                    }),
                    Ok(ModelEvent::ToolCallEnd { index: 0 }),
                    Ok(ModelEvent::ProviderReplayState(ProviderReplayState {
                        provider_kind: "openai_responses:scope-1".into(),
                        value: json!({"items":[{"type":"reasoning","encrypted_content":"enc-123"}]}),
                    })),
                    Ok(ModelEvent::Usage(Usage {
                        input_tokens: Some(100),
                        context_input_tokens: Some(120),
                        output_tokens: Some(50),
                        total_tokens: Some(170),
                        cache_read_tokens: Some(20),
                        cache_write_tokens: Some(10),
                        reasoning_tokens: Some(15),
                    })),
                    Ok(ModelEvent::Done(FinishReason::ToolUse)),
                ];
                Box::pin(stream::iter(events))
            }
            MockMode::SlowCancellable => Box::pin(async_stream::try_stream! {
                yield ModelEvent::Start { model_call_id: invocation.call_id };
                yield ModelEvent::TextStart;
                yield ModelEvent::TextDelta("partial".into());
                cancellation.cancelled().await;
            }),
        }
    }
}

#[tokio::test]
async fn run_ready_satisfies_harness_invariants_and_subagent_resolution() {
    let (_dir, store) = test_store().await;
    let claude = store
        .create_model(&sample_model_input(
            "My Claude",
            "claude-opus-4-6",
            ModelType::Anthropic,
        ))
        .await
        .expect("create claude");
    let gpt = store
        .create_model(&sample_model_input(
            "My Codex",
            "gpt-5.3-codex",
            ModelType::OpenAi,
        ))
        .await
        .expect("create gpt");

    let requested = InferenceRequestedModel {
        model_id: claude.model_hash.clone(),
        max_mode: false,
        parameters: Vec::new(),
        built_in_model: false,
    };
    let resolved = resolve_model(&requested, &store, None)
        .await
        .expect("resolve");
    let rules_dir = tempfile::tempdir().expect("rules dir");
    let rule_store =
        crate::cursor::services::knowledge::RuleStore::open(rules_dir.path().to_path_buf())
            .expect("rule store");
    rule_store
        .upsert(&crate::cursor::services::knowledge::RuleRecord {
            id: "19525615".into(),
            knowledge: "Global user rule content".into(),
            title: "[Untitled]".into(),
            created_at: "2026-12-10T11:48:14.231Z".into(),
            is_generated: false,
            git_origin: String::new(),
        })
        .expect("upsert global rule");
    rule_store
        .upsert(&crate::cursor::services::knowledge::RuleRecord {
            id: "19525616".into(),
            knowledge: "   ".into(),
            title: "Blank".into(),
            created_at: "2026-12-10T11:48:15.231Z".into(),
            is_generated: false,
            git_origin: String::new(),
        })
        .expect("upsert blank rule");
    rule_store
        .upsert(&crate::cursor::services::knowledge::RuleRecord {
            id: "19525617".into(),
            knowledge: "Global user rule content".into(),
            title: "Duplicate".into(),
            created_at: "2026-12-10T11:48:16.231Z".into(),
            is_generated: false,
            git_origin: String::new(),
        })
        .expect("upsert duplicate rule");

    let ready = build_run_ready(&requested, &resolved, &store, Some(rules_dir.path()))
        .await
        .expect("build run_ready");

    assert!(ready.supports_self_summary);
    assert!(ready.accepts_client_heartbeat);
    assert!(ready.accepts_agent_events);
    assert!(ready.accepts_aborted_finish);
    assert!(ready.accepts_subagent_model_resolution);
    assert!(!ready.accepts_delta_invocations);
    assert!(!ready.accepts_delta_base_seeds);
    assert_eq!(ready.routed_model_display_name, None);
    assert_eq!(ready.non_file_rules.len(), 1);
    assert_eq!(ready.non_file_rules[0].full_path, "user-rule/19525617");
    assert_eq!(ready.non_file_rules[0].content, "Global user rule content");
    assert_eq!(
        ready.non_file_rules[0].source,
        crate::cursor::protocol::inference::CURSOR_RULE_SOURCE_USER
    );
    assert_eq!(ready.non_file_rules[0].is_saved_user_rule, Some(true));
    assert!(ready.non_file_rules[0].r#type.is_some());
    assert_eq!(
        ready.resolved_model.as_ref().map(|m| m.model_id.as_str()),
        Some(claude.model_hash.as_str())
    );

    let auto_requested = InferenceRequestedModel {
        model_id: "auto".into(),
        max_mode: false,
        parameters: Vec::new(),
        built_in_model: false,
    };
    let auto_ready = build_run_ready(&auto_requested, &resolved, &store, None)
        .await
        .expect("build auto run_ready");
    assert_eq!(
        auto_ready.routed_model_display_name.as_deref(),
        Some("My Claude")
    );
    assert!(auto_ready.non_file_rules.is_empty());

    let meta = ready
        .prompt_model_metadata
        .as_ref()
        .expect("prompt metadata");
    assert_eq!(meta.vendor, "anthropic");
    assert_eq!(meta.prompt_version, "latest");
    assert!(!meta.use_dsv3_harness);
    assert_eq!(meta.self_identity_name, "My Claude");
    assert_eq!(meta.agent_token_limit, Some(256_000));
    assert_eq!(
        meta.feature_flags
            .get("dynamicToolProfile")
            .and_then(|flag| flag.value.as_ref()),
        Some(&run_inference_flag_value::Value::StringValue(
            "all-static".into()
        ))
    );

    let mode_ids: Vec<&str> = meta
        .agent_mode_configs
        .iter()
        .map(|row| row.mode_id.as_str())
        .collect();
    for required in ["agent", "chat", "plan", "debug", "multitask", "triage"] {
        assert!(
            mode_ids.contains(&required),
            "missing required mode row {required}"
        );
    }
    for row in &meta.agent_mode_configs {
        let targets: Vec<&str> = row
            .switch_mode_tool_config
            .as_ref()
            .map(|cfg| cfg.target_modes.iter().map(String::as_str).collect())
            .unwrap_or_default();
        assert!(
            !targets.contains(&"debug"),
            "mode {} must not offer debug as a SwitchMode target",
            row.mode_id
        );
        match row.mode_id.as_str() {
            "agent" | "plan" => assert_eq!(targets, vec!["plan", "agent"]),
            _ => assert!(
                targets.is_empty(),
                "mode {} should not expose SwitchMode targets",
                row.mode_id
            ),
        }
    }

    let subagent = meta
        .subagent_model_config
        .as_ref()
        .expect("subagent config");
    assert_eq!(subagent.force_policy, "none");
    assert!(!subagent.task_tool_omitted);
    assert!(subagent.models.iter().any(|m| m.slug == claude.model_hash));
    assert!(subagent.models.iter().any(|m| m.slug == gpt.model_hash));

    let resolution = resolve_subagent_models(
        &RunInferenceResolveSubagentModels {
            resolution_id: "res-1".into(),
            requested_models: vec![
                gpt.model_hash.clone(),
                "My Codex".into(),
                "unknown-official-fast".into(),
            ],
        },
        &resolved,
        &store,
    )
    .await
    .expect("resolve subagent models");
    assert_eq!(resolution.resolution_id, "res-1");
    assert_eq!(resolution.models.len(), 3);
    assert_eq!(
        resolution.models[0].resolved_slug.as_deref(),
        Some(gpt.model_hash.as_str())
    );
    assert_eq!(
        resolution.models[1].resolved_slug.as_deref(),
        Some(gpt.model_hash.as_str())
    );
    assert_eq!(
        resolution.models[2].resolved_slug.as_deref(),
        Some(claude.model_hash.as_str())
    );
}

#[tokio::test]
async fn request_translation_decodes_zstd_normalizes_schema_and_preserves_multimodal_and_replay() {
    let (_dir, store) = test_store().await;
    let model = store
        .create_model(&sample_model_input(
            "Claude Test",
            "claude-sonnet-4-6",
            ModelType::Anthropic,
        ))
        .await
        .expect("create model");
    let requested = InferenceRequestedModel {
        model_id: model.model_hash.clone(),
        max_mode: false,
        parameters: Vec::new(),
        built_in_model: false,
    };
    let resolved = resolve_model(&requested, &store, None)
        .await
        .expect("resolve");

    let png_b64 = STANDARD.encode([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A]);
    let stream_req = InferenceStreamRequest {
        messages: vec![
            InferenceCoreMessage {
                role: ROLE_SYSTEM,
                content: Some(inference_core_message::Content::Text("System rules".into())),
                ..Default::default()
            },
            InferenceCoreMessage {
                role: ROLE_USER,
                content: Some(inference_core_message::Content::Parts(
                    InferenceContentParts {
                        parts: vec![
                            InferenceContentPart {
                                part: Some(inference_content_part::Part::Text(InferenceTextPart {
                                    text: "inspect image".into(),
                                })),
                            },
                            InferenceContentPart {
                                part: Some(inference_content_part::Part::Image(
                                    InferenceImagePart {
                                        data: format!("data:image/png;base64,{png_b64}"),
                                        mime_type: None,
                                    },
                                )),
                            },
                        ],
                    },
                )),
                ..Default::default()
            },
            InferenceCoreMessage {
                role: ROLE_ASSISTANT,
                content: Some(inference_core_message::Content::Text("Calling Read".into())),
                tool_calls: vec![InferenceToolCall {
                    tool_call_id: "call-1".into(),
                    tool_name: "Read".into(),
                    args: None,
                    raw_tool_call_args: Some("{\"path\":\"img.png\"}".into()),
                    gemini_thought_signature: None,
                    gemini_thought_signature_model_name: None,
                }],
                reasoning_parts: vec![
                    InferenceReasoningPart {
                        is_redacted: false,
                        text: "need to read".into(),
                        signature: Some("sig-1".into()),
                        redacted_data: None,
                        model_name: None,
                        lineage_tag: None,
                    },
                    InferenceReasoningPart {
                        is_redacted: true,
                        text: String::new(),
                        signature: None,
                        redacted_data: Some("opaque-redacted".into()),
                        model_name: None,
                        lineage_tag: None,
                    },
                ],
                ..Default::default()
            },
            InferenceCoreMessage {
                role: ROLE_TOOL,
                content: Some(inference_core_message::Content::ToolContent(
                    InferenceToolResultContent {
                        parts: vec![InferenceToolResultPart {
                            tool_call_id: "call-1".into(),
                            tool_name: "Read".into(),
                            result: Some(prost_types::Value {
                                kind: Some(prost_types::value::Kind::StringValue(
                                    "image loaded".into(),
                                )),
                            }),
                            is_error: false,
                            experimental_content: vec![InferenceContentPart {
                                part: Some(inference_content_part::Part::Image(
                                    InferenceImagePart {
                                        data: png_b64.clone(),
                                        mime_type: Some("image/png".into()),
                                    },
                                )),
                            }],
                            cursor_tool_call_is_error: None,
                        }],
                    },
                )),
                ..Default::default()
            },
        ],
        tools: vec![InferenceAgentTool {
            name: "Batch".into(),
            description: "Run batch".into(),
            parameters: Some(crate::cursor::protocol::inference::json_to_prost_struct(
                &json!({
                    "jsonSchema": {
                        "type": "object",
                        "properties": {
                            "items": {
                                "type": "array",
                                "minItems": 1.0,
                                "maxItems": 5.0
                            }
                        }
                    }
                }),
            )),
            custom_tool_format: None,
        }],
        model_config: Some(InferenceModelConfig {
            max_tokens: Some(4096),
            temperature: Some(0.25),
            top_p: Some(0.9),
            stop_sequences: vec!["END".into()],
            top_k: None,
            continue_final_message: None,
        }),
        conversation_id: Some("conv-req".into()),
        ..Default::default()
    };

    let raw = stream_req.encode_to_vec();
    let zstd_data = zstd::stream::encode_all(raw.as_slice(), 3).expect("zstd");
    let invoke = RunInferenceInvokeModel {
        invocation_id: "inv-req".into(),
        request: None,
        purpose: 0,
        delta_base: None,
        config_fingerprint: None,
        compressed_request: Some(RunInferenceCompressedRequest {
            encoding: ENCODING_ZSTD,
            decoded_size: raw.len() as u32,
            data: zstd_data,
        }),
        request_encoding_arm: 0,
    };

    let cache = ReplayStateCache::default();
    let built = build_model_invocation("run-1", "conv-fallback", 1, &invoke, &resolved, &cache)
        .expect("build invocation");

    assert_eq!(built.request.prompt.instructions, "System rules");
    assert_eq!(built.request.prompt.tools.len(), 1);
    assert_eq!(built.request.prompt.tools[0].parameters["type"], "object");
    assert!(built.request.prompt.tools[0].parameters["properties"]["items"]["minItems"].is_i64());
    assert_eq!(built.request.model.max_output_tokens, Some(4096));
    assert_eq!(built.request.model.temperature, Some(0.25));
    assert_eq!(built.request.model.top_p, Some(0.9));
    assert_eq!(built.request.model.stop_sequences, vec!["END"]);

    assert_eq!(built.request.history.len(), 3);
    assert_eq!(built.request.history[0].role, Role::User);
    let ProjectedContent::Parts(user_parts) = &built.request.history[0].content else {
        panic!("expected user parts");
    };
    assert_eq!(user_parts.len(), 2);
    assert!(matches!(user_parts[1], ContentPart::Image { .. }));

    let ProjectedContent::Assistant {
        replay_state,
        calls,
        ..
    } = &built.request.history[1].content
    else {
        panic!("expected assistant");
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments["path"], "img.png");
    let replay = replay_state.as_ref().expect("anthropic replay");
    assert_eq!(replay.provider_kind, "anthropic");
    assert_eq!(replay.value["blocks"].as_array().unwrap().len(), 2);

    let ProjectedContent::ToolResult(tool_result) = &built.request.history[2].content else {
        panic!("expected tool result");
    };
    assert_eq!(tool_result.call_id, "call-1");
    assert_eq!(tool_result.content, "image loaded");
    assert_eq!(tool_result.provider_parts.len(), 2);
    assert!(matches!(
        tool_result.provider_parts[1],
        ContentPart::Image { .. }
    ));
}

#[tokio::test]
async fn end_to_end_session_streams_rich_turn_replays_state_and_handles_subagents_and_finish() {
    let (_dir, store) = test_store().await;
    let model = store
        .create_model(&sample_model_input(
            "Responses Test",
            "gpt-5.4",
            ModelType::OpenAi,
        ))
        .await
        .expect("create model");

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn Provider> = Arc::new(MockProvider {
        recorded: recorded.clone(),
        mode: MockMode::RichTurn,
    });
    let compiler = PromptCompiler::new(
        PromptAssets::load(
            &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("prompt/cursor"),
        )
        .expect("load prompts"),
    );
    let registry = TransportRegistry::new(store.clone(), provider, compiler);

    let request_id = "req-inf-e2e";
    let handle = registry
        .open_local_inference(request_id)
        .await
        .expect("open local inference");
    let mut rx = handle.subscribe();

    let conv_id = uuid::Uuid::new_v4().to_string();
    let run_req_msg = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::RunRequest(
            RunInferenceRunRequest {
                conversation_id: conv_id.clone(),
                requested_model: Some(InferenceRequestedModel {
                    model_id: model.model_hash.clone(),
                    max_mode: false,
                    parameters: Vec::new(),
                    built_in_model: false,
                }),
                agent_mode: Some("agent".into()),
                ..Default::default()
            },
        )),
        append_seq: 1,
    };
    handle
        .append(0, Bytes::from(run_req_msg.encode_to_vec()))
        .await
        .expect("append run_request");

    let first_frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout")
        .expect("frame");
    let (_, payload) = connect::decode_frames(&first_frame).expect("decode")[0].clone();
    let server_msg = RunInferenceServerMessage::decode(payload.as_ref()).expect("decode ready");
    assert!(matches!(
        server_msg.message,
        Some(run_inference_server_message::Message::RunReady(_))
    ));

    let invoke_msg = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::InvokeModel(
            RunInferenceInvokeModel {
                invocation_id: "inv-1".into(),
                request: Some(InferenceStreamRequest {
                    messages: vec![InferenceCoreMessage {
                        role: ROLE_USER,
                        content: Some(inference_core_message::Content::Text("hi".into())),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
        append_seq: 2,
    };
    handle
        .append(1, Bytes::from(invoke_msg.encode_to_vec()))
        .await
        .expect("append invoke");

    // Arrival order and retransmission must not create another provider call.
    handle
        .append(1, Bytes::from(invoke_msg.encode_to_vec()))
        .await
        .unwrap();
    let mut saw_thinking_sig = false;
    let mut saw_redacted = false;
    let mut saw_tool_complete = false;
    let mut saw_final_text = false;
    let mut saw_extended_usage = false;
    let mut cached_provider_msg_id: Option<String> = None;

    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout")
            .expect("frame");
        let (_, payload) = connect::decode_frames(&frame).expect("decode")[0].clone();
        let msg = RunInferenceServerMessage::decode(payload.as_ref()).expect("decode msg");
        match msg.message {
            Some(run_inference_server_message::Message::InvocationResponse(resp)) => {
                match resp.response.and_then(|r| r.response) {
                    Some(inference_stream_response::Response::ThinkingPart(part)) => {
                        if part.signature.as_deref() == Some("sig-abc") {
                            saw_thinking_sig = true;
                        }
                        if part.redacted_data.as_deref() == Some("redacted-blob") {
                            saw_redacted = true;
                        }
                    }
                    Some(inference_stream_response::Response::ToolCallPart(part)) => {
                        if part.is_complete {
                            saw_tool_complete = true;
                            assert_eq!(part.tool_name, "Read");
                            assert_eq!(part.args, "{\"path\":\"Cargo.toml\"}");
                        }
                    }
                    Some(inference_stream_response::Response::TextPart(part)) if part.is_final => {
                        saw_final_text = true;
                    }
                    Some(inference_stream_response::Response::ExtendedUsage(usage)) => {
                        saw_extended_usage = true;
                        assert_eq!(usage.input_tokens, 100);
                        assert_eq!(usage.output_tokens, 50);
                        assert_eq!(usage.cache_read_tokens, 20);
                        assert_eq!(usage.reasoning_tokens, Some(15));
                    }
                    Some(inference_stream_response::Response::ResponseInfo(info)) => {
                        let first = &info.messages[0];
                        assert_eq!(
                            first.assistant_part_order,
                            vec![
                                ASSISTANT_PART_REASONING,
                                ASSISTANT_PART_REASONING,
                                ASSISTANT_PART_TEXT,
                                ASSISTANT_PART_TOOL_CALL,
                            ]
                        );
                        cached_provider_msg_id = first.model_provider_message_id.clone();
                    }
                    _ => {}
                }
            }
            Some(run_inference_server_message::Message::InvocationEnd(end)) => {
                assert_eq!(end.invocation_id, "inv-1");
                assert!(end.error.is_none());
                break;
            }
            _ => {}
        }
    }

    assert!(saw_thinking_sig);
    assert!(saw_redacted);
    assert!(saw_tool_complete);
    assert!(saw_final_text);
    assert!(saw_extended_usage);
    let replay_id = cached_provider_msg_id.expect("provider message id for replay");

    handle
        .append(2, Bytes::from(invoke_msg.encode_to_vec()))
        .await
        .unwrap();
    let invoke_turn_2 = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::InvokeModel(
            RunInferenceInvokeModel {
                invocation_id: "inv-2".into(),
                request: Some(InferenceStreamRequest {
                    messages: vec![InferenceCoreMessage {
                        role: ROLE_ASSISTANT,
                        content: Some(inference_core_message::Content::Text("Hello world".into())),
                        model_provider_message_id: Some(replay_id),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
        append_seq: 3,
    };
    handle
        .append(3, Bytes::from(invoke_turn_2.encode_to_vec()))
        .await
        .expect("append turn 2");

    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout")
            .expect("frame");
        let (_, payload) = connect::decode_frames(&frame).expect("decode")[0].clone();
        let msg = RunInferenceServerMessage::decode(payload.as_ref()).expect("decode msg");
        if matches!(
            msg.message,
            Some(run_inference_server_message::Message::InvocationEnd(_))
        ) {
            break;
        }
    }

    {
        let invocations = recorded.lock().expect("lock");
        assert_eq!(invocations.len(), 2);
        let ProjectedContent::Assistant { replay_state, .. } =
            &invocations[1].request.history[0].content
        else {
            panic!("expected assistant message on turn 2");
        };
        let restored = replay_state.as_ref().expect("restored cached replay state");
        assert_eq!(restored.provider_kind, "openai_responses:scope-1");
    }

    let finish_msg = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::FinishRun(
            RunInferenceFinishRun {
                aborted: false,
                turn_completed: Some(true),
            },
        )),
        append_seq: 4,
    };
    handle
        .append(4, Bytes::from(finish_msg.encode_to_vec()))
        .await
        .expect("append finish");

    let end_frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout")
        .expect("end frame");
    assert_ne!(end_frame[0] & END_STREAM_FLAG, 0);
    handle.wait_closed().await;
}

#[tokio::test]
async fn cancel_invocation_aborts_in_flight_provider_stream() {
    let (_dir, store) = test_store().await;
    let model = store
        .create_model(&sample_model_input(
            "Slow Model",
            "gpt-5.4",
            ModelType::OpenAi,
        ))
        .await
        .expect("create model");

    let provider: Arc<dyn Provider> = Arc::new(MockProvider {
        recorded: Arc::new(Mutex::new(Vec::new())),
        mode: MockMode::SlowCancellable,
    });
    let compiler = PromptCompiler::new(
        PromptAssets::load(
            &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("prompt/cursor"),
        )
        .expect("load prompts"),
    );
    let registry = TransportRegistry::new(store.clone(), provider, compiler);

    let handle = registry
        .open_local_inference("req-cancel")
        .await
        .expect("open");
    let mut rx = handle.subscribe();

    let run_req = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::RunRequest(
            RunInferenceRunRequest {
                conversation_id: uuid::Uuid::new_v4().to_string(),
                requested_model: Some(InferenceRequestedModel {
                    model_id: model.model_hash.clone(),
                    max_mode: false,
                    parameters: Vec::new(),
                    built_in_model: false,
                }),
                ..Default::default()
            },
        )),
        append_seq: 1,
    };
    handle
        .append(0, Bytes::from(run_req.encode_to_vec()))
        .await
        .unwrap();
    let _ = rx.recv().await.unwrap();

    let invoke = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::InvokeModel(
            RunInferenceInvokeModel {
                invocation_id: "inv-slow".into(),
                request: Some(InferenceStreamRequest {
                    messages: vec![InferenceCoreMessage {
                        role: ROLE_USER,
                        content: Some(inference_core_message::Content::Text("wait".into())),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
        append_seq: 2,
    };
    handle
        .append(1, Bytes::from(invoke.encode_to_vec()))
        .await
        .unwrap();

    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout")
            .expect("frame");
        let (_, payload) = connect::decode_frames(&frame).unwrap()[0].clone();
        let msg = RunInferenceServerMessage::decode(payload.as_ref()).unwrap();
        if matches!(
            msg.message,
            Some(run_inference_server_message::Message::InvocationResponse(_))
        ) {
            break;
        }
    }

    let cancel = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::CancelInvocation(
            RunInferenceCancelInvocation {
                invocation_id: "inv-slow".into(),
            },
        )),
        append_seq: 3,
    };
    handle
        .append(2, Bytes::from(cancel.encode_to_vec()))
        .await
        .unwrap();

    loop {
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout")
            .expect("frame");
        let (_, payload) = connect::decode_frames(&frame).unwrap()[0].clone();
        let msg = RunInferenceServerMessage::decode(payload.as_ref()).unwrap();
        if let Some(run_inference_server_message::Message::InvocationEnd(end)) = msg.message {
            assert_eq!(end.invocation_id, "inv-slow");
            assert_eq!(end.error.as_ref().map(|e| e.code), Some(1));
            break;
        }
    }

    handle.disconnect();
    handle.wait_closed().await;
}

#[tokio::test]
async fn router_accepts_byok_binary_run_and_streams_native_sse() {
    let (_dir, store) = test_store().await;
    let model = store
        .create_model(&sample_model_input(
            "Local BYOK",
            "claude-opus-4-6",
            ModelType::Anthropic,
        ))
        .await
        .expect("create model");

    let provider: Arc<dyn Provider> = Arc::new(MockProvider {
        recorded: Arc::new(Mutex::new(Vec::new())),
        mode: MockMode::RichTurn,
    });
    let compiler = PromptCompiler::new(
        PromptAssets::load(
            &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("prompt/cursor"),
        )
        .expect("load prompts"),
    );
    let registry = TransportRegistry::new(store.clone(), provider, compiler);
    let clients = NetworkClients::new(store.clone());
    let app = cursor::router(registry.clone(), clients).expect("router");

    let byok_req_id = "req-router-byok";
    let byok_msg = RunInferenceClientMessage {
        message: Some(run_inference_client_message::Message::RunRequest(
            RunInferenceRunRequest {
                conversation_id: uuid::Uuid::new_v4().to_string(),
                requested_model: Some(InferenceRequestedModel {
                    model_id: model.model_hash.clone(),
                    max_mode: false,
                    parameters: Vec::new(),
                    built_in_model: false,
                }),
                ..Default::default()
            },
        )),
        append_seq: 1,
    };
    let bidi_req = ai::BidiAppendRequest {
        data: String::new(),
        request_id: Some(ai::BidiRequestId {
            request_id: byok_req_id.into(),
        }),
        append_seqno: 0,
        data_binary: byok_msg.encode_to_vec(),
    };
    let sse_app = app.clone();
    let stream_task = tokio::spawn(async move {
        sse_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .body(Body::from(
                        ai::BidiRequestId {
                            request_id: byok_req_id.into(),
                        }
                        .encode_to_vec(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::task::yield_now().await;
    assert!(!stream_task.is_finished());
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/aiserver.v1.BidiService/BidiAppend")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(bidi_req.encode_to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        registry.wait_route(byok_req_id).await,
        TransportRoute::LocalInference
    );

    let sse = tokio::time::timeout(Duration::from_secs(2), stream_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sse.status(), StatusCode::OK);
    assert_eq!(sse.headers()[header::CONTENT_TYPE], "text/event-stream");
    let session = registry.local_inference(byok_req_id).await.unwrap();
    assert!(registry.get_or_create(byok_req_id).await.is_err());
    drop(sse);
    tokio::time::timeout(Duration::from_secs(2), session.wait_closed())
        .await
        .unwrap();
    let next = registry.open_local_inference(byok_req_id).await.unwrap();
    tokio::task::yield_now().await;
    assert!(next.accepting_appends());
    assert!(registry.local_inference(byok_req_id).await.is_some());
    registry.shutdown().await;
}

#[tokio::test]
async fn stream_provider_invocation_serializes_parallel_tool_calls_without_overlap() {
    let events = vec![
        Ok(ModelEvent::Start {
            model_call_id: "call-1".into(),
        }),
        Ok(ModelEvent::ToolCallStart {
            index: 0,
            call_id: "tc-a".into(),
            name: "Read".into(),
        }),
        Ok(ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"path\":\"a".into(),
        }),
        Ok(ModelEvent::ToolCallStart {
            index: 1,
            call_id: "tc-b".into(),
            name: "Read".into(),
        }),
        Ok(ModelEvent::ToolCallArgumentsDelta {
            index: 1,
            delta: "{\"path\":\"b.rs\"}".into(),
        }),
        Ok(ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: ".rs\"}".into(),
        }),
        Ok(ModelEvent::ToolCallEnd { index: 0 }),
        Ok(ModelEvent::ToolCallEnd { index: 1 }),
        Ok(ModelEvent::Done(FinishReason::ToolUse)),
    ];
    let provider_stream: ProviderStream = Box::pin(stream::iter(events));
    let replay_cache = Arc::new(ReplayStateCache::default());
    let mut emitted = Vec::new();
    super::response::stream_provider_invocation(
        "inv-parallel".into(),
        "test-model".into(),
        200_000,
        provider_stream,
        replay_cache,
        |payload| {
            emitted.push(payload);
            true
        },
        CancellationToken::new(),
    )
    .await;

    let mut active_id: Option<String> = None;
    let mut completed_ids = Vec::new();
    for payload in emitted {
        let run_inference_server_message::Message::InvocationResponse(resp) = payload else {
            continue;
        };
        let Some(inference_stream_response::Response::ToolCallPart(part)) =
            resp.response.and_then(|r| r.response)
        else {
            continue;
        };
        assert!(
            !completed_ids.contains(&part.tool_call_id),
            "received chunk for already completed tool_call_id {}",
            part.tool_call_id
        );
        if let Some(current) = &active_id {
            assert_eq!(
                current, &part.tool_call_id,
                "overlapping tool call stream: active={current}, got={}",
                part.tool_call_id
            );
        }
        if part.is_complete {
            completed_ids.push(part.tool_call_id);
            active_id = None;
        } else {
            active_id = Some(part.tool_call_id);
        }
    }

    assert_eq!(completed_ids, vec!["tc-a", "tc-b"]);
    assert!(active_id.is_none());
}

#[tokio::test]
async fn native_invocation_reaches_http_provider_once_and_records_usage() {
    use crate::{
        plugin::{PluginRegistry, PluginRuntime},
        provider::{ModelKeyPool, ProviderRouter},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_dir, store) = test_store().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut model = sample_model_input("Native integration", "test-chat", ModelType::OpenAi);
    model.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    model.openai_endpoint = crate::model::OPENAI_CHAT_ENDPOINT.into();
    model.reasoning_effort = Some("ultra".into());
    let model = store.create_model(&model).await.unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let upstream=axum::Router::new().route("/v1/chat/completions",axum::routing::post(move |axum::Json(body):axum::Json<serde_json::Value>|async move {
        calls.fetch_add(1,Ordering::SeqCst);
        assert_eq!(body["model"],"test-chat");
        assert_eq!(body["reasoning_effort"],"ultra");
        assert_eq!(body["messages"][0]["role"],"user");
        let chunk=json!({"id":"local-call","choices":[{"index":0,"delta":{"content":"local answer"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}});
        ([(header::CONTENT_TYPE,"text/event-stream")],format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let clients = NetworkClients::new(store.clone());
    let plugins = PluginRegistry::managed(
        store.clone(),
        PluginRuntime::managed().unwrap(),
        "test".into(),
    )
    .unwrap();
    let provider = ProviderRouter::new(
        store.clone(),
        plugins,
        clients.clone(),
        ModelKeyPool::default(),
        Duration::from_secs(3),
        Duration::from_secs(3),
    );
    let registry = TransportRegistry::new(
        store.clone(),
        Arc::new(provider),
        PromptCompiler::new(PromptAssets::embedded().unwrap()),
    );
    let app = cursor::router(registry.clone(), clients).unwrap();
    let request_id = "native-http";
    let send = |sequence: i64, frame: run_inference_client_message::Message| {
        let app = app.clone();
        async move {
            let request = ai::BidiAppendRequest {
                request_id: Some(ai::BidiRequestId {
                    request_id: request_id.into(),
                }),
                append_seqno: sequence,
                data_binary: RunInferenceClientMessage {
                    message: Some(frame),
                    append_seq: sequence as u64 + 1,
                }
                .encode_to_vec(),
                ..Default::default()
            };
            let response = app
                .oneshot(
                    Request::post("/aiserver.v1.BidiService/BidiAppend")
                        .body(Body::from(request.encode_to_vec()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }
    };
    send(
        0,
        run_inference_client_message::Message::RunRequest(RunInferenceRunRequest {
            conversation_id: uuid::Uuid::new_v4().to_string(),
            requested_model: Some(InferenceRequestedModel {
                model_id: model.model_hash,
                ..Default::default()
            }),
            ..Default::default()
        }),
    )
    .await;
    let sse = app
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .body(Body::from(
                    ai::BidiRequestId {
                        request_id: request_id.into(),
                    }
                    .encode_to_vec(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let mut stream = sse.into_body().into_data_stream();
    let invoke = run_inference_client_message::Message::InvokeModel(RunInferenceInvokeModel {
        invocation_id: "same-id".into(),
        request: Some(InferenceStreamRequest {
            messages: vec![InferenceCoreMessage {
                role: ROLE_USER,
                content: Some(inference_core_message::Content::Text("hi".into())),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    });
    send(2, invoke.clone()).await;
    send(1, invoke).await;
    use futures_util::StreamExt;
    tokio::time::timeout(Duration::from_secs(6), async {
        while let Some(frame) = stream.next().await {
            let (_, data) = connect::decode_frames(&frame.unwrap())
                .unwrap()
                .pop()
                .unwrap();
            let msg = RunInferenceServerMessage::decode(data).unwrap();
            if let Some(run_inference_server_message::Message::InvocationEnd(end)) = msg.message {
                assert_eq!(end.error, None);
                return;
            }
        }
        panic!("missing invocation end");
    })
    .await
    .unwrap();
    send(
        3,
        run_inference_client_message::Message::FinishRun(Default::default()),
    )
    .await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let attempts = store.llm_calls(10).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "completed");
    assert_eq!(attempts[0].total_tokens, Some(15));
    server.abort();
    registry.shutdown().await;
}
