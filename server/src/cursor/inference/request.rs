use std::collections::VecDeque;

use base64::{engine::general_purpose::STANDARD, Engine};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::{
    cursor::protocol::inference::{
        decode_stream_request, inference_content_part, inference_core_message,
        normalize_tool_schema, prost_struct_to_json, prost_value_to_json, InferenceAgentTool,
        InferenceContentPart, InferenceCoreMessage, InferenceFilePart, InferenceImagePart,
        InferenceModelConfig, InferenceReasoningPart, InferenceToolCall, InferenceToolResultPart,
        RunInferenceInvokeModel, ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER,
    },
    model::{
        ContentPart, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        PromptSpec, ProviderReplayState, ProviderType, Role, ToolCallContent, ToolDefinition,
        ToolResultContent,
    },
    Error, Result,
};

use super::run_ready::{apply_requested_parameters, ResolvedInferenceModel};

const REPLAY_CACHE_CAPACITY: usize = 512;

#[derive(Default)]
pub struct ReplayStateCache {
    entries: Mutex<VecDeque<(String, ProviderReplayState)>>,
}

impl ReplayStateCache {
    pub fn insert(&self, message_id: String, state: ProviderReplayState) {
        if message_id.is_empty() {
            return;
        }
        let mut entries = self.entries.lock();
        if let Some(pos) = entries.iter().position(|(key, _)| key == &message_id) {
            entries.remove(pos);
        }
        if entries.len() >= REPLAY_CACHE_CAPACITY {
            entries.pop_front();
        }
        entries.push_back((message_id, state));
    }

    pub fn get(&self, message_id: &str) -> Option<ProviderReplayState> {
        let entries = self.entries.lock();
        entries
            .iter()
            .rev()
            .find(|(key, _)| key == message_id)
            .map(|(_, state)| state.clone())
    }
}

pub fn build_model_invocation(
    run_id: &str,
    conversation_id: &str,
    provider_call_index: u64,
    invoke: &RunInferenceInvokeModel,
    resolved: &ResolvedInferenceModel,
    replay_cache: &ReplayStateCache,
) -> Result<ModelInvocation> {
    let stream_request =
        decode_stream_request(invoke.request.clone(), invoke.compressed_request.as_ref())?
            .ok_or_else(|| {
                Error::Protocol("RunInferenceInvokeModel contains no stream request".into())
            })?;

    let mut system_sections = Vec::new();
    let mut history = Vec::new();

    for (index, message) in stream_request.messages.iter().enumerate() {
        match message.role {
            ROLE_SYSTEM => {
                let text = extract_text_only(message);
                if !text.is_empty() {
                    system_sections.push(text);
                }
            }
            ROLE_USER => {
                let parts = extract_user_parts(message);
                if !parts.is_empty() {
                    history.push(ProjectedMessage {
                        message_id: format!("user-{index}"),
                        role: Role::User,
                        content: ProjectedContent::Parts(parts),
                    });
                }
            }
            ROLE_ASSISTANT => {
                if let Some(projected) =
                    project_assistant_message(index, message, resolved.provider_type, replay_cache)
                {
                    history.push(projected);
                }
            }
            ROLE_TOOL => {
                if let Some(inference_core_message::Content::ToolContent(tool_content)) =
                    &message.content
                {
                    for (part_index, part) in tool_content.parts.iter().enumerate() {
                        history.push(project_tool_result(index, part_index, part));
                    }
                }
            }
            _ => {
                let parts = extract_user_parts(message);
                if !parts.is_empty() {
                    history.push(ProjectedMessage {
                        message_id: format!("msg-{index}"),
                        role: Role::User,
                        content: ProjectedContent::Parts(parts),
                    });
                }
            }
        }
    }

    let tools = stream_request
        .tools
        .iter()
        .map(project_tool_definition)
        .collect::<Vec<_>>();

    let mut model = resolved.base_spec.clone();
    if let Some(requested) = &stream_request.requested_model {
        apply_requested_parameters(&mut model, requested);
    }
    if let Some(config) = &stream_request.model_config {
        apply_model_config(&mut model, config);
    }

    let effective_conversation = stream_request
        .conversation_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .unwrap_or(conversation_id);

    // Invocation IDs are scoped to a native run, but SQLite call IDs are global.
    let call_id = format!(
        "{run_id}:native:{provider_call_index}:{}",
        invoke.invocation_id
    );

    Ok(ModelInvocation {
        call_id,
        run_id: run_id.to_owned(),
        conversation_id: effective_conversation.to_owned(),
        provider_call_index,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: system_sections.join("\n\n"),
                tools,
            },
            model,
            history,
        },
    })
}

fn apply_model_config(spec: &mut ModelSpec, config: &InferenceModelConfig) {
    if let Some(max_tokens) = config.max_tokens.filter(|tokens| *tokens > 0) {
        let requested = max_tokens as u64;
        spec.max_output_tokens = Some(match spec.max_output_tokens {
            Some(configured) => configured.min(requested),
            None => requested,
        });
    }
    if let Some(temperature) = config.temperature.filter(|value| value.is_finite()) {
        spec.temperature = Some(temperature);
    }
    if let Some(top_p) = config.top_p.filter(|value| value.is_finite()) {
        spec.top_p = Some(top_p);
    }
    if !config.stop_sequences.is_empty() {
        spec.stop_sequences = config.stop_sequences.clone();
    }
}

fn project_tool_definition(tool: &InferenceAgentTool) -> ToolDefinition {
    let raw_schema = tool
        .parameters
        .as_ref()
        .map(prost_struct_to_json)
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
    let mut parameters = normalize_tool_schema(raw_schema);
    if !parameters.is_object() {
        parameters = json!({"type": "object", "properties": {}});
    }
    ToolDefinition {
        name: tool.name.clone(),
        description: tool.description.clone(),
        parameters,
    }
}

fn extract_text_only(message: &InferenceCoreMessage) -> String {
    match &message.content {
        Some(inference_core_message::Content::Text(text)) => text.clone(),
        Some(inference_core_message::Content::Parts(parts)) => parts
            .parts
            .iter()
            .filter_map(|part| match &part.part {
                Some(inference_content_part::Part::Text(text)) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn extract_user_parts(message: &InferenceCoreMessage) -> Vec<ContentPart> {
    match &message.content {
        Some(inference_core_message::Content::Text(text)) => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![ContentPart::Text { text: text.clone() }]
            }
        }
        Some(inference_core_message::Content::Parts(parts)) => convert_content_parts(&parts.parts),
        _ => Vec::new(),
    }
}

fn convert_content_parts(parts: &[InferenceContentPart]) -> Vec<ContentPart> {
    let mut out = Vec::new();
    for part in parts {
        match &part.part {
            Some(inference_content_part::Part::Text(text)) => {
                if !text.text.is_empty() {
                    out.push(ContentPart::Text {
                        text: text.text.clone(),
                    });
                }
            }
            Some(inference_content_part::Part::Image(image)) => {
                if let Some(converted) = decode_image_part(image) {
                    out.push(converted);
                }
            }
            Some(inference_content_part::Part::File(file)) => {
                if let Some(converted) = decode_file_part(file) {
                    out.push(converted);
                }
            }
            None => {}
        }
    }
    out
}

fn decode_image_part(image: &InferenceImagePart) -> Option<ContentPart> {
    let (mime_type, payload) = decode_base64_or_data_url(
        &image.data,
        image.mime_type.as_deref().unwrap_or("image/png"),
    )?;
    Some(ContentPart::Image {
        mime_type,
        data: payload,
    })
}

fn decode_file_part(file: &InferenceFilePart) -> Option<ContentPart> {
    if file.media_type.starts_with("image/") {
        let (mime_type, payload) = decode_base64_or_data_url(&file.data, &file.media_type)?;
        return Some(ContentPart::Image {
            mime_type,
            data: payload,
        });
    }
    let decoded_text = STANDARD
        .decode(file.data.trim())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    if let Some(text) = decoded_text {
        let header = file
            .filename
            .as_deref()
            .map(|name| format!("[file: {name} ({})]\n", file.media_type))
            .unwrap_or_default();
        return Some(ContentPart::Text {
            text: format!("{header}{text}"),
        });
    }
    file.filename.as_ref().map(|name| ContentPart::Text {
        text: format!("[attached binary file: {name} ({})]", file.media_type),
    })
}

pub(crate) fn decode_base64_or_data_url(
    raw: &str,
    default_mime: &str,
) -> Option<(String, Vec<u8>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (mime, b64) = if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, data) = rest.split_once(',')?;
        let mime = meta
            .split(';')
            .next()
            .filter(|m| !m.is_empty())
            .unwrap_or(default_mime);
        (mime.to_owned(), data.trim())
    } else {
        (
            if default_mime.is_empty() {
                "image/png".to_owned()
            } else {
                default_mime.to_owned()
            },
            trimmed,
        )
    };
    let bytes = STANDARD.decode(b64).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some((mime, bytes))
}

fn project_assistant_message(
    index: usize,
    message: &InferenceCoreMessage,
    provider_type: ProviderType,
    replay_cache: &ReplayStateCache,
) -> Option<ProjectedMessage> {
    let text = if !message.assistant_text_parts.is_empty() {
        message.assistant_text_parts.join("")
    } else {
        extract_text_only(message)
    };

    let thinking = message
        .reasoning_parts
        .iter()
        .filter(|part| !part.is_redacted && !part.text.is_empty())
        .map(|part| part.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let calls = message
        .tool_calls
        .iter()
        .enumerate()
        .map(|(call_index, call)| project_tool_call(call_index, call))
        .collect::<Vec<_>>();

    let replay_state =
        resolve_assistant_replay_state(message, &thinking, provider_type, replay_cache);

    if text.is_empty() && thinking.is_empty() && calls.is_empty() && replay_state.is_none() {
        return None;
    }

    Some(ProjectedMessage {
        message_id: message
            .model_provider_message_id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("assistant-{index}")),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            text,
            thinking,
            replay_state,
            calls,
        },
    })
}

fn resolve_assistant_replay_state(
    message: &InferenceCoreMessage,
    thinking: &str,
    provider_type: ProviderType,
    replay_cache: &ReplayStateCache,
) -> Option<ProviderReplayState> {
    if let Some(id) = message
        .model_provider_message_id
        .as_deref()
        .filter(|id| !id.is_empty())
    {
        if let Some(cached) = replay_cache.get(id) {
            return Some(cached);
        }
    }
    match provider_type {
        ProviderType::Anthropic => build_anthropic_replay_state(&message.reasoning_parts),
        ProviderType::OpenAiChat => (!thinking.is_empty()).then(|| ProviderReplayState {
            provider_kind: "openai_chat".into(),
            value: json!({ "reasoning_content": thinking }),
        }),
        ProviderType::OpenAiResponses | ProviderType::Gemini | ProviderType::Plugin => None,
    }
}

fn build_anthropic_replay_state(parts: &[InferenceReasoningPart]) -> Option<ProviderReplayState> {
    let mut blocks = Vec::new();
    for part in parts {
        if part.is_redacted {
            if let Some(data) = part
                .redacted_data
                .as_deref()
                .filter(|data| !data.is_empty())
            {
                blocks.push(json!({
                    "type": "redacted_thinking",
                    "data": data,
                }));
            }
        } else if let Some(signature) = part
            .signature
            .as_deref()
            .filter(|signature| !signature.is_empty())
        {
            blocks.push(json!({
                "type": "thinking",
                "thinking": part.text,
                "signature": signature,
            }));
        }
    }
    (!blocks.is_empty()).then(|| ProviderReplayState {
        provider_kind: "anthropic".into(),
        value: json!({ "blocks": blocks }),
    })
}

fn project_tool_call(index: usize, call: &InferenceToolCall) -> ToolCallContent {
    let parsed_raw = call
        .raw_tool_call_args
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .filter(Value::is_object);
    let arguments = parsed_raw.unwrap_or_else(|| {
        call.args
            .as_ref()
            .map(prost_struct_to_json)
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    });
    ToolCallContent {
        index,
        call_id: call.tool_call_id.clone(),
        name: call.tool_name.clone(),
        arguments,
    }
}

fn project_tool_result(
    msg_index: usize,
    part_index: usize,
    part: &InferenceToolResultPart,
) -> ProjectedMessage {
    let content = match part.result.as_ref().map(prost_value_to_json) {
        Some(Value::String(text)) => text,
        Some(Value::Null) | None => String::new(),
        Some(other) => serde_json::to_string(&other).unwrap_or_default(),
    };
    let mut provider_parts = convert_content_parts(&part.experimental_content);
    if !provider_parts.is_empty() && !content.is_empty() {
        let has_matching_text = provider_parts.iter().any(|existing| match existing {
            ContentPart::Text { text } => text == &content,
            ContentPart::Image { .. } => false,
        });
        if !has_matching_text {
            provider_parts.insert(
                0,
                ContentPart::Text {
                    text: content.clone(),
                },
            );
        }
    }
    ProjectedMessage {
        message_id: format!("tool-{msg_index}-{part_index}"),
        role: Role::Tool,
        content: ProjectedContent::ToolResult(ToolResultContent {
            call_id: part.tool_call_id.clone(),
            name: part.tool_name.clone(),
            content,
            is_error: part.cursor_tool_call_is_error.unwrap_or(part.is_error),
            image: None,
            provider_parts,
        }),
    }
}
