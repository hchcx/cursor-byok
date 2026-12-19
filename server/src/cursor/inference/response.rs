use std::{collections::BTreeMap, sync::Arc};

use chrono::Utc;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    cursor::protocol::inference::{
        inference_stream_response::Response, json_to_prost_struct,
        run_inference_server_message::Message as ServerPayload, InferenceExtendedUsageInfo,
        InferenceInvocationIdInfo, InferenceReasoningPart, InferenceResponseInfo,
        InferenceResponseMessage, InferenceStreamError, InferenceStreamResponse,
        InferenceTextStreamPart, InferenceThinkingStreamPart, InferenceToolCall,
        InferenceToolCallStreamPart, InferenceUsageInfo, RunInferenceInvocationEnd,
        RunInferenceInvocationError, RunInferenceInvocationResponse, ASSISTANT_PART_REASONING,
        ASSISTANT_PART_TEXT, ASSISTANT_PART_TOOL_CALL, ERROR_TYPE_AUTHENTICATION,
        ERROR_TYPE_CONTENT_FILTER, ERROR_TYPE_INPUT_TOKEN_LIMIT, ERROR_TYPE_OUTPUT_TOKEN_LIMIT,
        ERROR_TYPE_OVERLOADED, ERROR_TYPE_PERMISSION, ERROR_TYPE_RATE_LIMIT, ERROR_TYPE_UNKNOWN,
        REFUSAL_UNSPECIFIED, ROLE_ASSISTANT,
    },
    model::{ProviderReplayState, Usage},
    provider::{ModelEvent, ProviderStream},
    Error,
};

use super::request::ReplayStateCache;

struct ActiveTool {
    call_id: String,
    name: String,
    args: String,
    ended: bool,
    completed_emitted: bool,
}

pub async fn stream_provider_invocation<F>(
    invocation_id: String,
    model_id: String,
    context_limit: u64,
    mut stream: ProviderStream,
    replay_cache: Arc<ReplayStateCache>,
    mut emit: F,
    cancel: CancellationToken,
) where
    F: FnMut(ServerPayload) -> bool,
{
    let send_response = |emit: &mut F, invocation_id: &str, response: Response| -> bool {
        emit(ServerPayload::InvocationResponse(
            RunInferenceInvocationResponse {
                invocation_id: invocation_id.to_owned(),
                response: Some(InferenceStreamResponse {
                    response: Some(response),
                }),
            },
        ))
    };

    if !send_response(
        &mut emit,
        &invocation_id,
        Response::InvocationId(InferenceInvocationIdInfo {
            invocation_id: invocation_id.clone(),
        }),
    ) {
        return;
    }

    let mut text_open = false;
    let mut current_text = String::new();
    let mut all_text = String::new();
    let mut text_parts: Vec<String> = Vec::new();

    let mut thinking_open = false;
    let mut current_thinking = String::new();
    let mut current_signature: Option<String> = None;
    let mut reasoning_parts: Vec<InferenceReasoningPart> = Vec::new();

    let mut part_order: Vec<i32> = Vec::new();
    let mut tools: BTreeMap<usize, ActiveTool> = BTreeMap::new();
    let mut active_streaming_tool: Option<usize> = None;
    let mut replay_state: Option<ProviderReplayState> = None;
    let mut saw_done = false;
    let mut failure: Option<Error> = None;

    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = emit(ServerPayload::InvocationEnd(RunInferenceInvocationEnd {
                    invocation_id,
                    error: Some(RunInferenceInvocationError {
                        code: 1,
                        message: "invocation cancelled".into(),
                        details: Vec::new(),
                        refusal: REFUSAL_UNSPECIFIED,
                    }),
                    delta_refused: None,
                }));
                return;
            }
            item = stream.next() => item,
        };

        let Some(item) = next else {
            break;
        };

        match item {
            Ok(event) => match event {
                ModelEvent::Start { .. } => {}
                ModelEvent::TextStart => {
                    if thinking_open {
                        flush_thinking(
                            &mut thinking_open,
                            &mut current_thinking,
                            &mut current_signature,
                            &mut reasoning_parts,
                            &mut part_order,
                            &model_id,
                            &invocation_id,
                            &mut emit,
                        );
                    }
                    text_open = true;
                }
                ModelEvent::TextDelta(delta) => {
                    if thinking_open {
                        flush_thinking(
                            &mut thinking_open,
                            &mut current_thinking,
                            &mut current_signature,
                            &mut reasoning_parts,
                            &mut part_order,
                            &model_id,
                            &invocation_id,
                            &mut emit,
                        );
                    }
                    text_open = true;
                    current_text.push_str(&delta);
                    all_text.push_str(&delta);
                    if !send_response(
                        &mut emit,
                        &invocation_id,
                        Response::TextPart(InferenceTextStreamPart {
                            text: delta,
                            is_final: false,
                        }),
                    ) {
                        return;
                    }
                }
                ModelEvent::TextEnd => {
                    flush_text(
                        &mut text_open,
                        &mut current_text,
                        &mut text_parts,
                        &mut part_order,
                    );
                }
                ModelEvent::ThinkingStart => {
                    flush_text(
                        &mut text_open,
                        &mut current_text,
                        &mut text_parts,
                        &mut part_order,
                    );
                    thinking_open = true;
                }
                ModelEvent::ThinkingDelta(delta) => {
                    flush_text(
                        &mut text_open,
                        &mut current_text,
                        &mut text_parts,
                        &mut part_order,
                    );
                    thinking_open = true;
                    current_thinking.push_str(&delta);
                    if !send_response(
                        &mut emit,
                        &invocation_id,
                        Response::ThinkingPart(InferenceThinkingStreamPart {
                            text: delta,
                            signature: None,
                            is_final: false,
                            is_already_summarized: None,
                            model_name: Some(model_id.clone()),
                            redacted_data: None,
                        }),
                    ) {
                        return;
                    }
                }
                ModelEvent::ThinkingSignature(signature) => {
                    current_signature = Some(signature.clone());
                    if !send_response(
                        &mut emit,
                        &invocation_id,
                        Response::ThinkingPart(InferenceThinkingStreamPart {
                            text: String::new(),
                            signature: Some(signature),
                            is_final: false,
                            is_already_summarized: None,
                            model_name: Some(model_id.clone()),
                            redacted_data: None,
                        }),
                    ) {
                        return;
                    }
                }
                ModelEvent::RedactedThinking(data) => {
                    flush_text(
                        &mut text_open,
                        &mut current_text,
                        &mut text_parts,
                        &mut part_order,
                    );
                    if thinking_open {
                        flush_thinking(
                            &mut thinking_open,
                            &mut current_thinking,
                            &mut current_signature,
                            &mut reasoning_parts,
                            &mut part_order,
                            &model_id,
                            &invocation_id,
                            &mut emit,
                        );
                    }
                    reasoning_parts.push(InferenceReasoningPart {
                        is_redacted: true,
                        text: String::new(),
                        signature: None,
                        redacted_data: Some(data.clone()),
                        model_name: Some(model_id.clone()),
                        lineage_tag: None,
                    });
                    part_order.push(ASSISTANT_PART_REASONING);
                    if !send_response(
                        &mut emit,
                        &invocation_id,
                        Response::ThinkingPart(InferenceThinkingStreamPart {
                            text: String::new(),
                            signature: None,
                            is_final: true,
                            is_already_summarized: None,
                            model_name: Some(model_id.clone()),
                            redacted_data: Some(data),
                        }),
                    ) {
                        return;
                    }
                }
                ModelEvent::ThinkingEnd => {
                    flush_thinking(
                        &mut thinking_open,
                        &mut current_thinking,
                        &mut current_signature,
                        &mut reasoning_parts,
                        &mut part_order,
                        &model_id,
                        &invocation_id,
                        &mut emit,
                    );
                }
                ModelEvent::ToolCallStart {
                    index,
                    call_id,
                    name,
                } => {
                    if thinking_open {
                        flush_thinking(
                            &mut thinking_open,
                            &mut current_thinking,
                            &mut current_signature,
                            &mut reasoning_parts,
                            &mut part_order,
                            &model_id,
                            &invocation_id,
                            &mut emit,
                        );
                    }
                    flush_text(
                        &mut text_open,
                        &mut current_text,
                        &mut text_parts,
                        &mut part_order,
                    );
                    if tools.values().any(|existing| existing.call_id == call_id) {
                        continue;
                    }
                    let start_now = active_streaming_tool.is_none();
                    tools.insert(
                        index,
                        ActiveTool {
                            call_id: call_id.clone(),
                            name: name.clone(),
                            args: String::new(),
                            ended: false,
                            completed_emitted: false,
                        },
                    );
                    if start_now {
                        active_streaming_tool = Some(index);
                        if !send_response(
                            &mut emit,
                            &invocation_id,
                            Response::ToolCallPart(InferenceToolCallStreamPart {
                                tool_call_id: call_id,
                                tool_name: name,
                                args: String::new(),
                                is_complete: false,
                                tool_index: Some(index as i32),
                                call_signature: None,
                            }),
                        ) {
                            return;
                        }
                    }
                }
                ModelEvent::ToolCallArgumentsDelta { index, delta } => {
                    if let Some(tool) = tools.get_mut(&index) {
                        if tool.ended {
                            continue;
                        }
                        tool.args.push_str(&delta);
                        if active_streaming_tool == Some(index) && !delta.is_empty() {
                            let call_id = tool.call_id.clone();
                            if !send_response(
                                &mut emit,
                                &invocation_id,
                                Response::ToolCallPart(InferenceToolCallStreamPart {
                                    tool_call_id: call_id,
                                    tool_name: String::new(),
                                    args: delta,
                                    is_complete: false,
                                    tool_index: Some(index as i32),
                                    call_signature: None,
                                }),
                            ) {
                                return;
                            }
                        }
                    }
                }
                ModelEvent::ToolCallEnd { index } => {
                    if let Some(tool) = tools.get_mut(&index) {
                        if !tool.ended {
                            tool.ended = true;
                            tool.args = normalize_tool_args_json(&tool.args);
                        }
                    }
                    if active_streaming_tool == Some(index) || active_streaming_tool.is_none() {
                        if let Some(tool) = tools.get_mut(&index) {
                            if tool.ended && !tool.completed_emitted {
                                tool.completed_emitted = true;
                                part_order.push(ASSISTANT_PART_TOOL_CALL);
                                if !send_response(
                                    &mut emit,
                                    &invocation_id,
                                    Response::ToolCallPart(InferenceToolCallStreamPart {
                                        tool_call_id: tool.call_id.clone(),
                                        tool_name: tool.name.clone(),
                                        args: tool.args.clone(),
                                        is_complete: true,
                                        tool_index: Some(index as i32),
                                        call_signature: None,
                                    }),
                                ) {
                                    return;
                                }
                            }
                        }
                        if active_streaming_tool == Some(index) {
                            active_streaming_tool = None;
                        }
                        for (next_index, next_tool) in &mut tools {
                            if next_tool.completed_emitted {
                                continue;
                            }
                            if next_tool.ended {
                                next_tool.completed_emitted = true;
                                part_order.push(ASSISTANT_PART_TOOL_CALL);
                                if !send_response(
                                    &mut emit,
                                    &invocation_id,
                                    Response::ToolCallPart(InferenceToolCallStreamPart {
                                        tool_call_id: next_tool.call_id.clone(),
                                        tool_name: next_tool.name.clone(),
                                        args: next_tool.args.clone(),
                                        is_complete: true,
                                        tool_index: Some(*next_index as i32),
                                        call_signature: None,
                                    }),
                                ) {
                                    return;
                                }
                            } else {
                                active_streaming_tool = Some(*next_index);
                                if !send_response(
                                    &mut emit,
                                    &invocation_id,
                                    Response::ToolCallPart(InferenceToolCallStreamPart {
                                        tool_call_id: next_tool.call_id.clone(),
                                        tool_name: next_tool.name.clone(),
                                        args: String::new(),
                                        is_complete: false,
                                        tool_index: Some(*next_index as i32),
                                        call_signature: None,
                                    }),
                                ) {
                                    return;
                                }
                                if !next_tool.args.is_empty()
                                    && !send_response(
                                        &mut emit,
                                        &invocation_id,
                                        Response::ToolCallPart(InferenceToolCallStreamPart {
                                            tool_call_id: next_tool.call_id.clone(),
                                            tool_name: String::new(),
                                            args: next_tool.args.clone(),
                                            is_complete: false,
                                            tool_index: Some(*next_index as i32),
                                            call_signature: None,
                                        }),
                                    )
                                {
                                    return;
                                }
                                break;
                            }
                        }
                    }
                }
                ModelEvent::ProviderReplayState(state) => {
                    replay_state = Some(state);
                }
                ModelEvent::Usage(usage) => {
                    if !emit_usage(&mut emit, &invocation_id, usage, context_limit) {
                        return;
                    }
                }
                ModelEvent::Done(_) => {
                    // Drain through EOF so the router can finish recording and
                    // report successful use of the leased key.
                    saw_done = true;
                }
            },
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }

    if !saw_done && failure.is_none() {
        failure = Some(Error::Provider("provider stream ended without Done".into()));
    }
    if let Some(error) = failure {
        let mapped = map_error(&error);
        let _ = send_response(
            &mut emit,
            &invocation_id,
            Response::Error(InferenceStreamError {
                message: mapped.message.clone(),
                code: mapped.code_str.to_owned(),
                is_input_token_limit_error: mapped.is_input_limit,
                is_output_token_limit_error: mapped.is_output_limit,
                error_type: mapped.error_type,
            }),
        );
        let _ = emit(ServerPayload::InvocationEnd(RunInferenceInvocationEnd {
            invocation_id,
            error: Some(RunInferenceInvocationError {
                code: mapped.connect_code,
                message: mapped.message,
                details: Vec::new(),
                refusal: REFUSAL_UNSPECIFIED,
            }),
            delta_refused: None,
        }));
        return;
    }

    if thinking_open {
        flush_thinking(
            &mut thinking_open,
            &mut current_thinking,
            &mut current_signature,
            &mut reasoning_parts,
            &mut part_order,
            &model_id,
            &invocation_id,
            &mut emit,
        );
    }
    flush_text(
        &mut text_open,
        &mut current_text,
        &mut text_parts,
        &mut part_order,
    );

    if let Some(active_index) = active_streaming_tool.take() {
        if let Some(tool) = tools.get_mut(&active_index) {
            if !tool.completed_emitted {
                if !tool.ended {
                    tool.ended = true;
                    tool.args = normalize_tool_args_json(&tool.args);
                }
                tool.completed_emitted = true;
                part_order.push(ASSISTANT_PART_TOOL_CALL);
                let _ = send_response(
                    &mut emit,
                    &invocation_id,
                    Response::ToolCallPart(InferenceToolCallStreamPart {
                        tool_call_id: tool.call_id.clone(),
                        tool_name: tool.name.clone(),
                        args: tool.args.clone(),
                        is_complete: true,
                        tool_index: Some(active_index as i32),
                        call_signature: None,
                    }),
                );
            }
        }
    }

    for (index, tool) in &mut tools {
        if !tool.completed_emitted {
            if !tool.ended {
                tool.ended = true;
                tool.args = normalize_tool_args_json(&tool.args);
            }
            tool.completed_emitted = true;
            part_order.push(ASSISTANT_PART_TOOL_CALL);
            let _ = send_response(
                &mut emit,
                &invocation_id,
                Response::ToolCallPart(InferenceToolCallStreamPart {
                    tool_call_id: tool.call_id.clone(),
                    tool_name: tool.name.clone(),
                    args: tool.args.clone(),
                    is_complete: true,
                    tool_index: Some(*index as i32),
                    call_signature: None,
                }),
            );
        }
    }

    let _ = send_response(
        &mut emit,
        &invocation_id,
        Response::TextPart(InferenceTextStreamPart {
            text: String::new(),
            is_final: true,
        }),
    );

    let provider_message_id = replay_state.map(|state| {
        let id = format!("byok-replay-{}", Uuid::new_v4());
        replay_cache.insert(id.clone(), state);
        id
    });

    let response_tools = tools
        .into_values()
        .map(|tool| {
            let parsed = serde_json::from_str::<Value>(&tool.args)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            InferenceToolCall {
                tool_call_id: tool.call_id,
                tool_name: tool.name,
                args: Some(json_to_prost_struct(&parsed)),
                raw_tool_call_args: Some(tool.args),
                gemini_thought_signature: None,
                gemini_thought_signature_model_name: None,
            }
        })
        .collect::<Vec<_>>();

    let response_id = format!("resp-{}", Uuid::new_v4());
    let response_message = InferenceResponseMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        role: ROLE_ASSISTANT,
        content: (!all_text.is_empty()).then_some(all_text),
        tool_calls: response_tools,
        tool_result: None,
        reasoning_parts,
        model_provider_message_id: provider_message_id,
        openai_phase: None,
        openai_phase_null: None,
        assistant_part_order: part_order,
        assistant_text_parts: text_parts,
        anthropic_native_content: None,
        lineage_tag: None,
        anthropic_thinking_prefix_digest: None,
    };

    let _ = send_response(
        &mut emit,
        &invocation_id,
        Response::ResponseInfo(InferenceResponseInfo {
            id: response_id,
            model: model_id,
            created_at: Utc::now().timestamp_millis(),
            messages: vec![response_message],
            error_message: None,
            supports_self_summary: Some(true),
            early_compaction_context_token_threshold: None,
            self_summary_flavor: None,
        }),
    );

    let _ = emit(ServerPayload::InvocationEnd(RunInferenceInvocationEnd {
        invocation_id,
        error: None,
        delta_refused: None,
    }));
}

fn flush_text(
    text_open: &mut bool,
    current_text: &mut String,
    text_parts: &mut Vec<String>,
    part_order: &mut Vec<i32>,
) {
    if !*text_open && current_text.is_empty() {
        return;
    }
    *text_open = false;
    if !current_text.is_empty() {
        text_parts.push(std::mem::take(current_text));
        part_order.push(ASSISTANT_PART_TEXT);
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_thinking<F>(
    thinking_open: &mut bool,
    current_thinking: &mut String,
    current_signature: &mut Option<String>,
    reasoning_parts: &mut Vec<InferenceReasoningPart>,
    part_order: &mut Vec<i32>,
    model_id: &str,
    invocation_id: &str,
    emit: &mut F,
) where
    F: FnMut(ServerPayload) -> bool,
{
    if !*thinking_open && current_thinking.is_empty() && current_signature.is_none() {
        return;
    }
    *thinking_open = false;
    let text = std::mem::take(current_thinking);
    let signature = current_signature.take();
    if !text.is_empty() || signature.is_some() {
        reasoning_parts.push(InferenceReasoningPart {
            is_redacted: false,
            text,
            signature,
            redacted_data: None,
            model_name: Some(model_id.to_owned()),
            lineage_tag: None,
        });
        part_order.push(ASSISTANT_PART_REASONING);
    }
    let _ = emit(ServerPayload::InvocationResponse(
        RunInferenceInvocationResponse {
            invocation_id: invocation_id.to_owned(),
            response: Some(InferenceStreamResponse {
                response: Some(Response::ThinkingPart(InferenceThinkingStreamPart {
                    text: String::new(),
                    signature: None,
                    is_final: true,
                    is_already_summarized: None,
                    model_name: Some(model_id.to_owned()),
                    redacted_data: None,
                })),
            }),
        },
    ));
}

fn emit_usage<F>(emit: &mut F, invocation_id: &str, usage: Usage, context_limit: u64) -> bool
where
    F: FnMut(ServerPayload) -> bool,
{
    let to_i32 = |value: u64| value.min(i32::MAX as u64) as i32;
    let prompt_tokens = usage
        .context_input_tokens
        .or(usage.input_tokens)
        .unwrap_or(0);
    let completion_tokens = usage.output_tokens.unwrap_or(0);
    let total_tokens = usage
        .total_tokens
        .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));

    let sent_usage = emit(ServerPayload::InvocationResponse(
        RunInferenceInvocationResponse {
            invocation_id: invocation_id.to_owned(),
            response: Some(InferenceStreamResponse {
                response: Some(Response::Usage(InferenceUsageInfo {
                    prompt_tokens: to_i32(prompt_tokens),
                    completion_tokens: to_i32(completion_tokens),
                    total_tokens: Some(to_i32(total_tokens)),
                })),
            }),
        },
    ));
    if !sent_usage {
        return false;
    }

    emit(ServerPayload::InvocationResponse(
        RunInferenceInvocationResponse {
            invocation_id: invocation_id.to_owned(),
            response: Some(InferenceStreamResponse {
                response: Some(Response::ExtendedUsage(InferenceExtendedUsageInfo {
                    input_tokens: to_i32(usage.input_tokens.unwrap_or(0)),
                    output_tokens: to_i32(completion_tokens),
                    cache_read_tokens: to_i32(usage.cache_read_tokens.unwrap_or(0)),
                    cache_write_tokens: to_i32(usage.cache_write_tokens.unwrap_or(0)),
                    max_tokens: to_i32(context_limit),
                    reasoning_tokens: usage.reasoning_tokens.map(to_i32),
                    context_input_tokens: Some(to_i32(prompt_tokens)),
                    analytics_reasoning_tokens: usage.reasoning_tokens.map(to_i32),
                    analytics_reasoning_tokens_outside_output: None,
                    analytics_cache_write_tokens: usage.cache_write_tokens.map(to_i32),
                })),
            }),
        },
    ))
}

fn normalize_tool_args_json(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "{}".into();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(_)) => trimmed.to_owned(),
        _ => "{}".into(),
    }
}

struct MappedError {
    message: String,
    code_str: &'static str,
    connect_code: i32,
    error_type: i32,
    is_input_limit: bool,
    is_output_limit: bool,
}

fn map_error(error: &Error) -> MappedError {
    match error {
        Error::Cancelled => MappedError {
            message: "invocation cancelled".into(),
            code_str: "canceled",
            connect_code: 1,
            error_type: ERROR_TYPE_UNKNOWN,
            is_input_limit: false,
            is_output_limit: false,
        },
        Error::Provider(message) => map_provider_failure(message, None, None, None),
        Error::ProviderRejected(failure) => map_provider_failure(
            &failure.message,
            Some(failure.status),
            failure.error_code.as_deref(),
            failure.error_type.as_deref(),
        ),
        Error::ProviderRateLimited { message, .. } => {
            map_provider_failure(message, Some(429), None, None)
        }
        Error::Config(message) => MappedError {
            message: message.clone(),
            code_str: "failed_precondition",
            connect_code: 9,
            error_type: ERROR_TYPE_UNKNOWN,
            is_input_limit: false,
            is_output_limit: false,
        },
        Error::RunNotFound(message) => MappedError {
            message: message.clone(),
            code_str: "not_found",
            connect_code: 5,
            error_type: ERROR_TYPE_UNKNOWN,
            is_input_limit: false,
            is_output_limit: false,
        },
        Error::Http(err) => MappedError {
            message: err.to_string(),
            code_str: "unavailable",
            connect_code: 14,
            error_type: ERROR_TYPE_OVERLOADED,
            is_input_limit: false,
            is_output_limit: false,
        },
        other => MappedError {
            message: other.to_string(),
            code_str: "internal",
            connect_code: 13,
            error_type: ERROR_TYPE_UNKNOWN,
            is_input_limit: false,
            is_output_limit: false,
        },
    }
}

fn map_provider_failure(
    message: &str,
    status: Option<u16>,
    code: Option<&str>,
    error_type: Option<&str>,
) -> MappedError {
    let lower = message.to_ascii_lowercase();
    let code_lower = code.unwrap_or_default().to_ascii_lowercase();
    let type_lower = error_type.unwrap_or_default().to_ascii_lowercase();
    let is_input_limit = code_lower.contains("context_length")
        || lower.contains("context length")
        || lower.contains("prompt is too long")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("input token limit");
    if is_input_limit {
        return MappedError {
            message: message.to_owned(),
            code_str: "invalid_argument",
            connect_code: 3,
            error_type: ERROR_TYPE_INPUT_TOKEN_LIMIT,
            is_input_limit: true,
            is_output_limit: false,
        };
    }

    let is_output_limit = lower.contains("max_tokens")
        || lower.contains("output token limit")
        || code_lower.contains("max_output_tokens");
    if is_output_limit {
        return MappedError {
            message: message.to_owned(),
            code_str: "invalid_argument",
            connect_code: 3,
            error_type: ERROR_TYPE_OUTPUT_TOKEN_LIMIT,
            is_input_limit: false,
            is_output_limit: true,
        };
    }

    if status == Some(429) || type_lower.contains("rate_limit") || code_lower.contains("rate_limit")
    {
        return MappedError {
            message: message.to_owned(),
            code_str: "resource_exhausted",
            connect_code: 8,
            error_type: ERROR_TYPE_RATE_LIMIT,
            is_input_limit: false,
            is_output_limit: false,
        };
    }

    if status == Some(401)
        || type_lower.contains("authentication")
        || code_lower.contains("invalid_api_key")
    {
        return MappedError {
            message: message.to_owned(),
            code_str: "unauthenticated",
            connect_code: 16,
            error_type: ERROR_TYPE_AUTHENTICATION,
            is_input_limit: false,
            is_output_limit: false,
        };
    }

    if status == Some(403) || type_lower.contains("permission") {
        return MappedError {
            message: message.to_owned(),
            code_str: "permission_denied",
            connect_code: 7,
            error_type: ERROR_TYPE_PERMISSION,
            is_input_limit: false,
            is_output_limit: false,
        };
    }

    if matches!(status, Some(502 | 503 | 529))
        || type_lower.contains("overloaded")
        || lower.contains("overloaded")
    {
        return MappedError {
            message: message.to_owned(),
            code_str: "unavailable",
            connect_code: 14,
            error_type: ERROR_TYPE_OVERLOADED,
            is_input_limit: false,
            is_output_limit: false,
        };
    }

    if code_lower.contains("content_filter")
        || type_lower.contains("content_policy")
        || lower.contains("content filter")
        || lower.contains("safety")
    {
        return MappedError {
            message: message.to_owned(),
            code_str: "invalid_argument",
            connect_code: 3,
            error_type: ERROR_TYPE_CONTENT_FILTER,
            is_input_limit: false,
            is_output_limit: false,
        };
    }

    MappedError {
        message: message.to_owned(),
        code_str: "internal",
        connect_code: 13,
        error_type: ERROR_TYPE_UNKNOWN,
        is_input_limit: false,
        is_output_limit: false,
    }
}
