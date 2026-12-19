//! Implements the native Google Gemini `streamGenerateContent` provider adapter.
//!
//! `ProviderConfig::request_url` must be the full streaming URL, for example
//! `https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse`.
//! The API key is sent as `x-goog-api-key`.
use std::collections::{BTreeMap, HashSet};

use async_stream::try_stream;
use base64::{engine::general_purpose::STANDARD, Engine};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use crate::{
    config::ProviderConfig,
    model::{
        ContentPart, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        ProviderReplayState, Role, ToolCallContent, ToolDefinition, ToolResultContent, Usage,
    },
    Error, Result,
};

use super::{
    attempt::{send_once, Attempt},
    map_sse_error, provider_event_error,
    recorder::recorded_headers,
    CallRecorder, FinishReason, ModelEvent, Provider, ProviderStream,
};

const PROVIDER_LABEL: &str = "Gemini";
const REPLAY_PROVIDER_KIND: &str = "gemini";

pub struct GeminiProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl GeminiProvider {
    pub fn new(client: reqwest::Client, config: ProviderConfig) -> Self {
        Self {
            client,
            config,
            recorder: None,
        }
    }

    pub fn with_recorder(mut self, recorder: Option<CallRecorder>) -> Self {
        self.recorder = recorder;
        self
    }
}

impl Provider for GeminiProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> ProviderStream {
        let client = self.client.clone();
        let config = self.config.clone();
        let recorder = self.recorder.clone();
        Box::pin(try_stream! {
            let ModelInvocation { call_id, provider_call_index, request, .. } = invocation;
            let body = gemini_request_body(&request, &config)?;
            let request_headers = recorded_headers(&config, &[("content-type", "application/json")]);
            if let Some(recorder) = &recorder {
                recorder.request(request_headers, &body).await?;
            }
            let attempt = send_once(
                PROVIDER_LABEL,
                || client.post(&config.request_url)
                    .header("x-goog-api-key", &config.api_key)
                    .headers(config.custom_headers.clone())
                    .json(&body),
                &cancellation,
                recorder.as_ref(),
            ).await?;
            let Attempt::Response(response) = attempt else { return };
            yield ModelEvent::Start { model_call_id: call_id };

            let chunk_recorder = recorder.clone();
            let chunks = response.bytes_stream()
                .map(|chunk| chunk.map_err(Error::from))
                .then(move |chunk| {
                    let recorder = chunk_recorder.clone();
                    async move {
                        let chunk = chunk?;
                        if let Some(recorder) = recorder { recorder.response_chunk(&chunk).await?; }
                        Ok::<_, Error>(chunk)
                    }
                });
            let source = chunks.eventsource();
            futures_util::pin_mut!(source);
            let mut state = GeminiStreamState::new(provider_call_index);
            loop {
                let event = tokio::select! {
                    _ = cancellation.cancelled() => { return; }
                    event = source.next() => event,
                };
                let Some(event) = event else { break; };
                let event = event.map_err(|error| map_sse_error(PROVIDER_LABEL, error))?;
                let Some(value) = parse_gemini_event(&event.data)? else { continue; };
                for event in state.handle_chunk(&value)? {
                    yield event;
                }
            }
            for event in state.finish()? {
                yield event;
            }
        })
    }
}

/// Accumulates one Gemini streaming response.
///
/// Gemini returns complete `functionCall` parts rather than OpenAI-style
/// argument fragments. Each observed part becomes exactly one tool call; a
/// repeated `functionCall.id` is treated as the same call, never a second one.
struct GeminiStreamState {
    provider_call_index: u64,
    text_open: bool,
    thinking_open: bool,
    next_tool_index: usize,
    seen_call_ids: HashSet<String>,
    /// Signature keyed by the tool-call index emitted to the run engine.
    tool_signatures: BTreeMap<usize, String>,
    /// Signature attached to the final non-thought text part.
    text_signature: Option<String>,
    saw_tool: bool,
    usage: Option<Usage>,
    finish: Option<FinishReason>,
}

impl GeminiStreamState {
    fn new(provider_call_index: u64) -> Self {
        Self {
            provider_call_index,
            text_open: false,
            thinking_open: false,
            next_tool_index: 0,
            seen_call_ids: HashSet::new(),
            tool_signatures: BTreeMap::new(),
            text_signature: None,
            saw_tool: false,
            usage: None,
            finish: None,
        }
    }

    fn handle_chunk(&mut self, value: &Value) -> Result<Vec<ModelEvent>> {
        if let Some(error) = provider_event_error(PROVIDER_LABEL, value) {
            return Err(error);
        }
        if let Some(reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
        {
            return Err(Error::Provider(format!(
                "Gemini prompt was blocked: {reason}"
            )));
        }
        if let Some(usage) = value.get("usageMetadata").filter(|usage| !usage.is_null()) {
            merge_usage(self.usage.get_or_insert_default(), gemini_usage(usage));
        }
        if self.finish.is_some() {
            // Usage may trail the finish chunk; content after a finish reason is not
            // part of the response and must not be appended twice.
            return Ok(Vec::new());
        }
        let Some(candidate) = value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first())
        else {
            return Ok(Vec::new());
        };

        let mut events = Vec::new();
        if let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                self.push_part(part, &mut events)?;
            }
        }
        if let Some(reason) = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty() && *reason != "FINISH_REASON_UNSPECIFIED")
        {
            let detail = candidate.get("finishMessage").and_then(Value::as_str);
            self.finish = Some(map_gemini_finish(reason, self.saw_tool, detail)?);
        }
        Ok(events)
    }

    fn push_part(&mut self, part: &Value, events: &mut Vec<ModelEvent>) -> Result<()> {
        let signature = part
            .get("thoughtSignature")
            .and_then(Value::as_str)
            .filter(|signature| !signature.is_empty());

        if let Some(call) = part.get("functionCall") {
            self.close_thinking(events);
            self.close_text(events);
            let name = call
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Provider("Gemini function call is missing name".into()))?;
            let index = self.next_tool_index;
            let call_id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("gemini_{}_{}", self.provider_call_index, index));
            if !self.seen_call_ids.insert(call_id.clone()) {
                // The same functionCall part repeated in another stream chunk is the
                // same tool call, not a second invocation.
                return Ok(());
            }
            self.next_tool_index += 1;
            if let Some(signature) = signature {
                self.tool_signatures.insert(index, signature.to_owned());
            }
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            let arguments = match &args {
                Value::String(arguments) => arguments.clone(),
                arguments => serde_json::to_string(arguments)?,
            };
            self.saw_tool = true;
            events.push(ModelEvent::ToolCallStart {
                index,
                call_id,
                name: name.to_owned(),
            });
            events.push(ModelEvent::ToolCallArgumentsDelta {
                index,
                delta: arguments,
            });
            events.push(ModelEvent::ToolCallEnd { index });
            return Ok(());
        }

        if part
            .get("thought")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.close_text(events);
            if let Some(text) = part
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                if !self.thinking_open {
                    self.thinking_open = true;
                    events.push(ModelEvent::ThinkingStart);
                }
                events.push(ModelEvent::ThinkingDelta(text.into()));
            }
            return Ok(());
        }

        self.close_thinking(events);
        if let Some(signature) = signature {
            self.text_signature = Some(signature.to_owned());
        }
        if let Some(text) = part
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            if !self.text_open {
                self.text_open = true;
                events.push(ModelEvent::TextStart);
            }
            events.push(ModelEvent::TextDelta(text.into()));
        }
        Ok(())
    }

    fn close_text(&mut self, events: &mut Vec<ModelEvent>) {
        if self.text_open {
            self.text_open = false;
            events.push(ModelEvent::TextEnd);
        }
    }

    fn close_thinking(&mut self, events: &mut Vec<ModelEvent>) {
        if self.thinking_open {
            self.thinking_open = false;
            events.push(ModelEvent::ThinkingEnd);
        }
    }

    fn finish(&mut self) -> Result<Vec<ModelEvent>> {
        let mut events = Vec::new();
        self.close_thinking(&mut events);
        self.close_text(&mut events);
        let Some(finish) = self.finish else {
            return Err(Error::Provider(
                "Gemini stream ended without finishReason".into(),
            ));
        };
        if !self.tool_signatures.is_empty() || self.text_signature.is_some() {
            let mut value = Map::new();
            if !self.tool_signatures.is_empty() {
                let mut signatures = Map::new();
                for (index, signature) in &self.tool_signatures {
                    signatures.insert(index.to_string(), Value::String(signature.clone()));
                }
                value.insert("functionCallSignatures".into(), Value::Object(signatures));
            }
            if let Some(signature) = &self.text_signature {
                value.insert("textSignature".into(), Value::String(signature.clone()));
            }
            events.push(ModelEvent::ProviderReplayState(ProviderReplayState {
                provider_kind: REPLAY_PROVIDER_KIND.into(),
                value: Value::Object(value),
            }));
        }
        if let Some(usage) = self.usage {
            events.push(ModelEvent::Usage(usage));
        }
        events.push(ModelEvent::Done(finish));
        Ok(events)
    }
}

fn parse_gemini_event(data: &str) -> Result<Option<Value>> {
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    serde_json::from_str(data)
        .map(Some)
        .map_err(|error| Error::Provider(format!("Gemini SSE returned malformed JSON: {error}")))
}

fn gemini_request_body(request: &ModelRequest, config: &ProviderConfig) -> Result<Value> {
    let contents = gemini_contents(&request.history)?;
    let mut body = json!({ "contents": contents });
    if !request.prompt.instructions.is_empty() {
        body["systemInstruction"] = json!({
            "parts": [{ "text": request.prompt.instructions }],
        });
    }
    if !request.prompt.tools.is_empty() {
        body["tools"] = json!([{
            "functionDeclarations": gemini_function_declarations(&request.prompt.tools),
        }]);
    }
    if let Some(generation) = gemini_generation_config(&request.model, config.max_output_tokens) {
        body["generationConfig"] = generation;
    }
    merge_gemini_extra_params(&mut body, &request.model.extra_params)?;
    Ok(body)
}

fn gemini_contents(messages: &[ProjectedMessage]) -> Result<Vec<Value>> {
    let mut contents = Vec::new();
    for message in messages {
        let (role, parts) = match &message.content {
            ProjectedContent::Parts(parts) => {
                (gemini_role(&message.role), gemini_content_parts(parts))
            }
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                ..
            } => (
                "model",
                gemini_assistant_parts(text, replay_state.as_ref(), calls),
            ),
            ProjectedContent::ToolResult(result) => {
                ("user", vec![gemini_function_response(result)])
            }
        };
        if parts.is_empty() {
            continue;
        }
        push_gemini_content(&mut contents, role, parts);
    }
    if contents.is_empty() {
        return Err(Error::Protocol("Gemini request has no contents".into()));
    }
    if contents[0].get("role").and_then(Value::as_str) != Some("user") {
        return Err(Error::Protocol(
            "Gemini contents must start with a user message".into(),
        ));
    }
    Ok(contents)
}

fn gemini_content_parts(parts: &[ContentPart]) -> Vec<Value> {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } if text.is_empty() => None,
            ContentPart::Text { text } => Some(json!({ "text": text })),
            ContentPart::Image { mime_type, data } => Some(json!({
                "inlineData": {
                    "mimeType": mime_type,
                    "data": STANDARD.encode(data),
                },
            })),
        })
        .collect()
}

fn gemini_assistant_parts(
    text: &str,
    replay_state: Option<&ProviderReplayState>,
    calls: &[ToolCallContent],
) -> Vec<Value> {
    let (text_signature, call_signatures) = replay_signatures(replay_state);
    let mut parts = Vec::with_capacity(calls.len() + usize::from(!text.is_empty()));
    if !text.is_empty() {
        let mut part = json!({ "text": text });
        if let Some(signature) = text_signature {
            part["thoughtSignature"] = Value::String(signature);
        }
        parts.push(part);
    }
    for call in calls {
        let mut part = json!({
            "functionCall": {
                "name": call.name,
                "args": call.arguments,
                "id": call.call_id,
            },
        });
        if let Some(signature) = call_signatures.get(&call.index) {
            part["thoughtSignature"] = Value::String(signature.clone());
        }
        parts.push(part);
    }
    parts
}

fn gemini_function_response(result: &ToolResultContent) -> Value {
    let mut response = Map::new();
    let key = if result.is_error { "error" } else { "result" };
    response.insert(key.into(), Value::String(result.content.clone()));
    let mut function_response = json!({
        "name": result.name,
        "response": Value::Object(response),
        "id": result.call_id,
    });
    let parts = result
        .provider_parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Image { mime_type, data } => Some(json!({
                "inlineData": {
                    "mimeType": mime_type,
                    "data": STANDARD.encode(data),
                },
            })),
            ContentPart::Text { .. } => None,
        })
        .collect::<Vec<_>>();
    if !parts.is_empty() {
        function_response["parts"] = Value::Array(parts);
    }
    json!({ "functionResponse": function_response })
}

fn push_gemini_content(contents: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if let Some(last) = contents.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some(role) {
            if let Some(existing) = last.get_mut("parts").and_then(Value::as_array_mut) {
                existing.append(&mut parts);
                return;
            }
        }
    }
    contents.push(json!({ "role": role, "parts": parts }));
}

fn gemini_role(role: &Role) -> &'static str {
    match role {
        Role::Assistant => "model",
        Role::System | Role::User | Role::Tool => "user",
    }
}

fn gemini_function_declarations(tools: &[ToolDefinition]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let mut declaration = json!({
                "name": tool.name,
                "description": tool.description,
            });
            if !tool.parameters.is_null() {
                declaration["parametersJsonSchema"] = tool.parameters.clone();
            }
            declaration
        })
        .collect()
}

fn gemini_generation_config(
    model: &ModelSpec,
    route_max_output_tokens: Option<u64>,
) -> Option<Value> {
    let mut config = Map::new();
    if let Some(max) = model.max_output_tokens.or(route_max_output_tokens) {
        config.insert("maxOutputTokens".into(), json!(max));
    }
    if let Some(temperature) = model.temperature {
        config.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = model.top_p {
        config.insert("topP".into(), json!(top_p));
    }
    if !model.stop_sequences.is_empty() {
        config.insert("stopSequences".into(), json!(model.stop_sequences));
    }
    if let Some(thinking) = gemini_thinking_config(model) {
        config.insert("thinkingConfig".into(), thinking);
    }
    (!config.is_empty()).then_some(Value::Object(config))
}

fn gemini_thinking_config(model: &ModelSpec) -> Option<Value> {
    if !model.reasoning.enabled && model.reasoning.effort.is_none() {
        return None;
    }
    let mut config = Map::new();
    config.insert("includeThoughts".into(), Value::Bool(true));
    if supports_thinking_level(&model.model_id) {
        if let Some(effort) = &model.reasoning.effort {
            config.insert(
                "thinkingLevel".into(),
                json!(gemini_thinking_level(&model.model_id, effort)),
            );
        }
    } else {
        // Gemini 2.5 uses a token budget; -1 keeps dynamic thinking enabled.
        config.insert("thinkingBudget".into(), json!(-1));
    }
    Some(Value::Object(config))
}

fn supports_thinking_level(model_id: &str) -> bool {
    let model_id = model_id
        .strip_prefix("models/")
        .unwrap_or(model_id)
        .to_ascii_lowercase();
    model_id.starts_with("gemini-3")
        || model_id.starts_with("gemini-4")
        || model_id.starts_with("gemini-nano-banana")
}

/// 各 Gemini 模型实际支持的 `thinkingLevel` 档位。
///
/// 依据官方 Gemini thinking 文档的「Levels Supported」表格
/// (https://ai.google.dev/gemini-api/docs/thinking#thinking-levels)：
///
/// | 模型 | 支持档位 |
/// | --- | --- |
/// | gemini-4-carbon / gemini-4-argon | low, medium, high |
/// | gemini-4-neon / gemini-4-hydrogen | low, medium, high, xhigh |
/// | gemini-3.8-flash | low, medium, high |
/// | gemini-3.6-flash | minimal, low, medium, high |
/// | gemini-3.5-flash-lite | minimal, low, medium, high |
/// | gemini-3.1-pro-preview | low, medium, high |
/// | gemini-3.1-flash-lite | minimal, low, medium, high |
/// | gemini-3.1-flash-lite-image | minimal, high |
/// | gemini-3-flash-preview | minimal, low, medium, high |
/// | gemini-3-pro-preview | low, high |
/// | gemini-robotics-er-2-preview | minimal, low, medium, high |
///
/// 首版只下发表格中明确列出的档位：未知型号一律只发所有型号都合法的 `HIGH`，
/// 不凭型号名猜测 `LOW` / `MEDIUM` / `MINIMAL`。
#[derive(Clone, Copy)]
struct ThinkingLevels {
    minimal: bool,
    low: bool,
    medium: bool,
    xhigh: bool,
}

fn thinking_levels(model_id: &str) -> ThinkingLevels {
    let model_id = model_id
        .strip_prefix("models/")
        .unwrap_or(model_id)
        .to_ascii_lowercase();
    // 前缀顺序从最具体的模型名到最宽的家族前缀，先命中先返回。
    if model_id.starts_with("gemini-3.1-flash-lite-image") {
        // Nano Banana 2 Lite：只有 minimal / high。
        ThinkingLevels {
            minimal: true,
            low: false,
            medium: false,
            xhigh: false,
        }
    } else if model_id.starts_with("gemini-3-pro-preview") {
        // Gemini 3 Pro：只有 low / high。
        ThinkingLevels {
            minimal: false,
            low: true,
            medium: false,
            xhigh: false,
        }
    } else if model_id.starts_with("gemini-4-neon") || model_id.starts_with("gemini-4-hydrogen") {
        // Gemini 4 Neon/Hydrogen：low / medium / high / xhigh。
        ThinkingLevels {
            minimal: false,
            low: true,
            medium: true,
            xhigh: true,
        }
    } else if model_id.starts_with("gemini-4")
        || model_id.starts_with("gemini-3.8-flash")
        || model_id.starts_with("gemini-3.1-pro")
    {
        // Gemini 4.x、3.8 Flash 与 3.1 Pro：low / medium / high（无 xhigh）。
        ThinkingLevels {
            minimal: false,
            low: true,
            medium: true,
            xhigh: false,
        }
    } else if model_id.starts_with("gemini-3.6-flash")
        || model_id.starts_with("gemini-3.5-flash-lite")
        || model_id.starts_with("gemini-3.1-flash-lite")
        || model_id.starts_with("gemini-3-flash-preview")
        || model_id.starts_with("gemini-robotics-er-2")
    {
        // 3.6 Flash、3.5 Flash-Lite、Flash-Lite、3 Flash Preview 与 robotics-er-2：
        // 四个档位都支持。
        ThinkingLevels {
            minimal: true,
            low: true,
            medium: true,
            xhigh: false,
        }
    } else if model_id.contains("-image") || model_id.starts_with("gemini-nano-banana") {
        // 表格未列出的图像型号：只有 high 对所有型号都合法。
        ThinkingLevels {
            minimal: false,
            low: false,
            medium: false,
            xhigh: false,
        }
    } else {
        // 其他未在官方表格确认的型号：只发所有型号都合法的 high。
        ThinkingLevels {
            minimal: false,
            low: false,
            medium: false,
            xhigh: false,
        }
    }
}

pub(crate) fn supported_thinking_efforts(model_id: &str) -> Vec<(&'static str, &'static str)> {
    let levels = thinking_levels(model_id);
    let mut efforts = Vec::with_capacity(5);
    if levels.minimal {
        efforts.push(("minimal", "Minimal"));
    }
    if levels.low {
        efforts.push(("low", "Low"));
    }
    if levels.medium {
        efforts.push(("medium", "Medium"));
    }
    efforts.push(("high", "High"));
    if levels.xhigh {
        efforts.push(("xhigh", "Extra High"));
    }
    efforts
}

fn gemini_thinking_level(model_id: &str, effort: &str) -> &'static str {
    let levels = thinking_levels(model_id);
    match effort.to_ascii_lowercase().as_str() {
        "minimal" if levels.minimal => "MINIMAL",
        "low" if levels.low => "LOW",
        "medium" if levels.medium => "MEDIUM",
        "xhigh" if levels.xhigh => "XHIGH",
        _ => "HIGH",
    }
}

fn replay_signatures(
    replay_state: Option<&ProviderReplayState>,
) -> (Option<String>, BTreeMap<usize, String>) {
    let Some(replay_state) =
        replay_state.filter(|state| state.provider_kind == REPLAY_PROVIDER_KIND)
    else {
        return (None, BTreeMap::new());
    };
    let text_signature = replay_state
        .value
        .get("textSignature")
        .and_then(Value::as_str)
        .filter(|signature| !signature.is_empty())
        .map(str::to_owned);
    let mut call_signatures = BTreeMap::new();
    if let Some(signatures) = replay_state
        .value
        .get("functionCallSignatures")
        .and_then(Value::as_object)
    {
        for (index, signature) in signatures {
            let (Ok(index), Some(signature)) = (
                index.parse::<usize>(),
                signature.as_str().filter(|signature| !signature.is_empty()),
            ) else {
                continue;
            };
            call_signatures.insert(index, signature.to_owned());
        }
    }
    (text_signature, call_signatures)
}

fn merge_gemini_extra_params(body: &mut Value, extra: &Value) -> Result<()> {
    let extra = extra
        .as_object()
        .ok_or_else(|| Error::Config("model extra params must be an object".into()))?;
    let body = body
        .as_object_mut()
        .ok_or_else(|| Error::Provider("Gemini request body is not an object".into()))?;
    for (name, value) in extra {
        if matches!(
            name.as_str(),
            "contents" | "systemInstruction" | "tools" | "toolConfig" | "model" | "stream"
        ) {
            return Err(Error::Config(format!(
                "model extra params cannot replace {name}"
            )));
        }
        body.insert(name.clone(), value.clone());
    }
    Ok(())
}

fn map_gemini_finish(
    reason: &str,
    saw_tool: bool,
    finish_message: Option<&str>,
) -> Result<FinishReason> {
    match reason {
        "STOP" => Ok(if saw_tool {
            FinishReason::ToolUse
        } else {
            FinishReason::Stop
        }),
        "MAX_TOKENS" | "CONTINUATION" => Ok(FinishReason::Length),
        "SAFETY"
        | "RECITATION"
        | "LANGUAGE"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_OTHER"
        | "NO_IMAGE"
        | "IMAGE_RECITATION"
        | "PUP_LIMITED_DISABLED" => Ok(FinishReason::Stop),
        "MALFORMED_FUNCTION_CALL"
        | "UNEXPECTED_TOOL_CALL"
        | "TOO_MANY_TOOL_CALLS"
        | "MISSING_THOUGHT_SIGNATURE"
        | "MALFORMED_RESPONSE"
        | "ESCALATION" => {
            let detail = finish_message
                .filter(|message| !message.is_empty())
                .map(|message| format!(": {message}"))
                .unwrap_or_default();
            Err(Error::Provider(format!(
                "Gemini stream finished with {reason}{detail}"
            )))
        }
        _ => Ok(if saw_tool {
            FinishReason::ToolUse
        } else {
            FinishReason::Stop
        }),
    }
}

pub(crate) fn gemini_usage(value: &Value) -> Usage {
    let input_tokens = value.get("promptTokenCount").and_then(Value::as_u64);
    let thoughts_tokens = value.get("thoughtsTokenCount").and_then(Value::as_u64);
    let output_tokens = match (
        value.get("candidatesTokenCount").and_then(Value::as_u64),
        thoughts_tokens,
    ) {
        (Some(candidates), Some(thoughts)) => candidates.checked_add(thoughts),
        (Some(candidates), None) => Some(candidates),
        (None, Some(thoughts)) => Some(thoughts),
        (None, None) => None,
    };
    Usage {
        input_tokens,
        context_input_tokens: input_tokens,
        output_tokens,
        total_tokens: value.get("totalTokenCount").and_then(Value::as_u64),
        cache_read_tokens: value.get("cachedContentTokenCount").and_then(Value::as_u64),
        cache_write_tokens: None,
        reasoning_tokens: thoughts_tokens,
    }
}

fn merge_usage(total: &mut Usage, update: Usage) {
    merge_usage_field(&mut total.input_tokens, update.input_tokens);
    merge_usage_field(&mut total.context_input_tokens, update.context_input_tokens);
    merge_usage_field(&mut total.output_tokens, update.output_tokens);
    merge_usage_field(&mut total.total_tokens, update.total_tokens);
    merge_usage_field(&mut total.cache_read_tokens, update.cache_read_tokens);
    merge_usage_field(&mut total.cache_write_tokens, update.cache_write_tokens);
    merge_usage_field(&mut total.reasoning_tokens, update.reasoning_tokens);
    if total.total_tokens.is_none() {
        total.total_tokens = total
            .context_input_tokens
            .zip(total.output_tokens)
            .and_then(|(input, output)| input.checked_add(output));
    }
}

fn merge_usage_field(total: &mut Option<u64>, update: Option<u64>) {
    if let Some(update) = update {
        *total = Some(total.map_or(update, |current| current.max(update)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::ProviderKind,
        model::{PromptSpec, ReasoningSpec},
    };
    use serde_json::json;
    use std::time::Duration;

    fn config() -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::Gemini,
            request_url: "https://example.test/v1beta/models/gemini-3-pro-preview:streamGenerateContent?alt=sse".into(),
            api_key: "test-key".into(),
            custom_headers: reqwest::header::HeaderMap::new(),
            max_output_tokens: None,
            request_timeout: Duration::from_secs(60),
            allowed_body_fields: None,
        }
    }

    fn invocation(history: Vec<ProjectedMessage>, tools: Vec<ToolDefinition>) -> ModelInvocation {
        let mut model = ModelSpec::new("gemini-3-pro-preview");
        model.reasoning = ReasoningSpec {
            enabled: true,
            effort: Some("high".into()),
        };
        model.max_output_tokens = Some(1234);
        ModelInvocation {
            call_id: "model-call".into(),
            run_id: "run".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 3,
            request: ModelRequest {
                prompt: PromptSpec {
                    instructions: "system rules".into(),
                    tools,
                },
                model,
                history,
            },
        }
    }

    fn assistant_tool_message(replay_state: Option<ProviderReplayState>) -> ProjectedMessage {
        ProjectedMessage {
            message_id: "assistant-1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: "calling".into(),
                thinking: "why".into(),
                replay_state,
                calls: vec![
                    ToolCallContent {
                        index: 0,
                        call_id: "call-0".into(),
                        name: "get_weather".into(),
                        arguments: json!({ "city": "Paris" }),
                    },
                    ToolCallContent {
                        index: 1,
                        call_id: "call-1".into(),
                        name: "get_weather".into(),
                        arguments: json!({ "city": "London" }),
                    },
                ],
            },
        }
    }

    #[test]
    fn request_serializes_system_images_parallel_tools_and_thought_signatures() {
        let history = vec![
            ProjectedMessage {
                message_id: "user-1".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![
                    ContentPart::Text {
                        text: "look".into(),
                    },
                    ContentPart::Image {
                        mime_type: "image/png".into(),
                        data: vec![1, 2, 3],
                    },
                ]),
            },
            assistant_tool_message(Some(ProviderReplayState {
                provider_kind: "gemini".into(),
                value: json!({ "functionCallSignatures": { "0": "SIG-A" } }),
            })),
            ProjectedMessage {
                message_id: "tool-0".into(),
                role: Role::Tool,
                content: ProjectedContent::ToolResult(ToolResultContent {
                    call_id: "call-0".into(),
                    name: "get_weather".into(),
                    content: "15C".into(),
                    is_error: false,
                    image: None,
                    provider_parts: Vec::new(),
                }),
            },
            ProjectedMessage {
                message_id: "tool-1".into(),
                role: Role::Tool,
                content: ProjectedContent::ToolResult(ToolResultContent {
                    call_id: "call-1".into(),
                    name: "get_weather".into(),
                    content: "12C".into(),
                    is_error: false,
                    image: None,
                    provider_parts: Vec::new(),
                }),
            },
        ];
        let tools = vec![ToolDefinition {
            name: "get_weather".into(),
            description: "weather".into(),
            parameters: json!({
                "type": "object",
                "properties": { "city": { "type": "string" } },
                "required": ["city"],
            }),
        }];
        let invocation = invocation(history, tools);

        let body = gemini_request_body(&invocation.request, &config()).unwrap();

        assert_eq!(
            body["systemInstruction"]["parts"][0]["text"],
            "system rules"
        );
        assert_eq!(body["contents"].as_array().unwrap().len(), 3);
        assert_eq!(body["contents"][0]["role"], "user");
        assert_eq!(
            body["contents"][0]["parts"][1]["inlineData"]["data"],
            "AQID"
        );
        assert_eq!(body["contents"][1]["role"], "model");
        assert_eq!(body["contents"][1]["parts"][1]["thoughtSignature"], "SIG-A");
        assert!(body["contents"][1]["parts"][2]
            .get("thoughtSignature")
            .is_none());
        assert_eq!(body["contents"][2]["role"], "user");
        assert_eq!(body["contents"][2]["parts"].as_array().unwrap().len(), 2);
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["id"],
            "call-0"
        );
        assert_eq!(
            body["contents"][2]["parts"][1]["functionResponse"]["id"],
            "call-1"
        );
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
            json!({
                "type": "object",
                "properties": { "city": { "type": "string" } },
                "required": ["city"],
            })
        );
        assert_eq!(body["generationConfig"]["maxOutputTokens"], json!(1234));
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["includeThoughts"],
            json!(true)
        );
    }

    #[test]
    fn history_without_replay_state_never_invents_a_signature() {
        let message = assistant_tool_message(None);
        let ProjectedContent::Assistant {
            text,
            replay_state,
            calls,
            ..
        } = &message.content
        else {
            panic!("expected assistant content");
        };

        let parts = gemini_assistant_parts(text, replay_state.as_ref(), calls);

        assert_eq!(parts.len(), 3);
        assert!(parts[1].get("thoughtSignature").is_none());
        assert!(parts[2].get("thoughtSignature").is_none());
    }

    #[test]
    fn text_signature_is_replayed_on_the_assistant_text_part() {
        let state = ProviderReplayState {
            provider_kind: "gemini".into(),
            value: json!({ "textSignature": "SIG-T" }),
        };

        let parts = gemini_assistant_parts("answer", Some(&state), &[]);

        assert_eq!(
            parts,
            vec![json!({
                "text": "answer",
                "thoughtSignature": "SIG-T",
            })]
        );
    }

    #[test]
    fn parallel_function_calls_emit_one_call_each_and_replay_the_first_signature() {
        let mut state = GeminiStreamState::new(3);
        let chunk = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        {
                            "functionCall": {
                                "name": "get_weather",
                                "args": { "city": "Paris" },
                                "id": "call-a"
                            },
                            "thoughtSignature": "SIG-A"
                        },
                        {
                            "functionCall": {
                                "name": "get_weather",
                                "args": { "city": "London" },
                                "id": "call-b"
                            }
                        }
                    ]
                }
            }]
        });

        let events = state.handle_chunk(&chunk).unwrap();
        assert_eq!(events.len(), 6);
        assert!(matches!(
            &events[0],
            ModelEvent::ToolCallStart { index: 0, call_id, name }
                if call_id == "call-a" && name == "get_weather"
        ));
        assert!(matches!(
            &events[1],
            ModelEvent::ToolCallArgumentsDelta { index: 0, delta }
                if delta == "{\"city\":\"Paris\"}"
        ));
        assert!(matches!(events[2], ModelEvent::ToolCallEnd { index: 0 }));
        assert!(matches!(
            &events[3],
            ModelEvent::ToolCallStart { index: 1, call_id, .. } if call_id == "call-b"
        ));
        assert!(matches!(events[5], ModelEvent::ToolCallEnd { index: 1 }));

        // A repeated part with the same function-call id is not a second invocation.
        assert!(state.handle_chunk(&chunk).unwrap().is_empty());

        let finish = json!({
            "candidates": [{ "finishReason": "STOP" }],
            "usageMetadata": {
                "promptTokenCount": 10,
                "candidatesTokenCount": 4,
                "thoughtsTokenCount": 2,
                "cachedContentTokenCount": 3,
                "totalTokenCount": 16
            }
        });
        assert!(state.handle_chunk(&finish).unwrap().is_empty());
        let events = state.finish().unwrap();

        let replay = events
            .iter()
            .find_map(|event| match event {
                ModelEvent::ProviderReplayState(state) => Some(&state.value),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            replay,
            &json!({ "functionCallSignatures": { "0": "SIG-A" } })
        );
        let usage = events
            .iter()
            .find_map(|event| match event {
                ModelEvent::Usage(usage) => Some(*usage),
                _ => None,
            })
            .unwrap();
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(6));
        assert_eq!(usage.reasoning_tokens, Some(2));
        assert_eq!(usage.cache_read_tokens, Some(3));
        assert_eq!(usage.total_tokens, Some(16));
        assert_eq!(
            events.last(),
            Some(&ModelEvent::Done(FinishReason::ToolUse))
        );
    }

    #[test]
    fn streamed_thoughts_and_text_open_and_close_once_and_keep_the_text_signature() {
        let mut state = GeminiStreamState::new(0);
        let events = state
            .handle_chunk(&json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "text": "thinking", "thought": true },
                            { "text": "answer" }
                        ]
                    }
                }]
            }))
            .unwrap();
        assert!(matches!(events[0], ModelEvent::ThinkingStart));
        assert!(matches!(&events[1], ModelEvent::ThinkingDelta(text) if text == "thinking"));
        assert!(matches!(events[2], ModelEvent::ThinkingEnd));
        assert!(matches!(events[3], ModelEvent::TextStart));
        assert!(matches!(&events[4], ModelEvent::TextDelta(text) if text == "answer"));

        let events = state
            .handle_chunk(&json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "text": " more", "thoughtSignature": "TEXT-SIG" }]
                    }
                }]
            }))
            .unwrap();
        assert_eq!(events, vec![ModelEvent::TextDelta(" more".into())]);

        state
            .handle_chunk(&json!({ "candidates": [{ "finishReason": "STOP" }] }))
            .unwrap();
        let events = state.finish().unwrap();
        assert_eq!(events[0], ModelEvent::TextEnd);
        assert!(matches!(
            &events[1],
            ModelEvent::ProviderReplayState(replay)
                if replay.value == json!({ "textSignature": "TEXT-SIG" })
        ));
        assert_eq!(events[2], ModelEvent::Done(FinishReason::Stop));
    }

    #[test]
    fn empty_events_are_skipped_and_malformed_or_unfinished_streams_fail() {
        assert_eq!(parse_gemini_event("   ").unwrap(), None);
        assert_eq!(parse_gemini_event("[DONE]").unwrap(), None);
        assert!(matches!(
            parse_gemini_event("{").unwrap_err(),
            Error::Provider(message) if message.contains("malformed JSON")
        ));

        let mut state = GeminiStreamState::new(0);
        assert!(state.handle_chunk(&json!({})).unwrap().is_empty());
        assert!(matches!(
            state.finish().unwrap_err(),
            Error::Provider(message) if message.contains("without finishReason")
        ));

        let mut empty = GeminiStreamState::new(0);
        empty
            .handle_chunk(&json!({ "candidates": [{ "finishReason": "STOP" }] }))
            .unwrap();
        assert_eq!(
            empty.finish().unwrap(),
            vec![ModelEvent::Done(FinishReason::Stop)]
        );
    }

    #[test]
    fn provider_errors_and_prompt_blocks_surface_as_provider_errors() {
        let mut state = GeminiStreamState::new(0);
        let error = state
            .handle_chunk(&json!({ "error": { "code": 400, "message": "API key not valid" } }))
            .unwrap_err();
        assert!(matches!(
            error,
            Error::Provider(message) if message == "Gemini error: API key not valid"
        ));

        let error = state
            .handle_chunk(&json!({ "promptFeedback": { "blockReason": "SAFETY" } }))
            .unwrap_err();
        assert!(matches!(
            error,
            Error::Provider(message) if message.contains("SAFETY")
        ));
    }

    #[test]
    fn finish_reasons_map_to_normalized_outcomes_and_malformed_calls_fail() {
        assert_eq!(
            map_gemini_finish("STOP", false, None).unwrap(),
            FinishReason::Stop
        );
        assert_eq!(
            map_gemini_finish("STOP", true, None).unwrap(),
            FinishReason::ToolUse
        );
        assert_eq!(
            map_gemini_finish("MAX_TOKENS", true, None).unwrap(),
            FinishReason::Length
        );
        assert_eq!(
            map_gemini_finish("CONTINUATION", false, None).unwrap(),
            FinishReason::Length
        );
        assert_eq!(
            map_gemini_finish("SAFETY", false, None).unwrap(),
            FinishReason::Stop
        );
        assert_eq!(
            map_gemini_finish("SOMETHING_NEW", true, None).unwrap(),
            FinishReason::ToolUse
        );
        let error =
            map_gemini_finish("MALFORMED_FUNCTION_CALL", false, Some("bad args")).unwrap_err();
        assert!(matches!(
            error,
            Error::Provider(message)
                if message.contains("MALFORMED_FUNCTION_CALL") && message.contains("bad args")
        ));
    }

    #[test]
    fn tool_results_use_function_response_with_error_and_image_parts() {
        let result = ToolResultContent {
            call_id: "call-1".into(),
            name: "Read".into(),
            content: "boom".into(),
            is_error: true,
            image: None,
            provider_parts: vec![
                ContentPart::Text {
                    text: "boom".into(),
                },
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: vec![9, 9],
                },
            ],
        };

        let part = gemini_function_response(&result);

        assert_eq!(part["functionResponse"]["id"], "call-1");
        assert_eq!(part["functionResponse"]["response"]["error"], "boom");
        assert!(part["functionResponse"]["response"].get("result").is_none());
        assert_eq!(
            part["functionResponse"]["parts"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            part["functionResponse"]["parts"][0]["inlineData"]["data"],
            "CQk="
        );
    }

    #[test]
    fn gemini_25_uses_a_dynamic_thinking_budget_instead_of_a_thinking_level() {
        let mut model = ModelSpec::new("gemini-2.5-flash");
        model.reasoning = ReasoningSpec {
            enabled: true,
            effort: Some("high".into()),
        };

        let config = gemini_generation_config(&model, None).unwrap();

        assert_eq!(config["thinkingConfig"]["thinkingBudget"], json!(-1));
        assert!(config["thinkingConfig"].get("thinkingLevel").is_none());
    }

    #[test]
    fn thinking_levels_are_clamped_to_each_models_documented_support() {
        assert_eq!(gemini_thinking_level("gemini-3-pro-preview", "low"), "LOW");
        assert_eq!(
            gemini_thinking_level("gemini-3-pro-preview", "medium"),
            "HIGH"
        );
        assert_eq!(
            gemini_thinking_level("gemini-3-pro-preview", "xhigh"),
            "HIGH"
        );
        assert_eq!(
            gemini_thinking_level("gemini-3.1-pro-preview", "medium"),
            "MEDIUM"
        );
        // Gemini 3 Flash Preview 在官方表格中有四个档位。
        assert_eq!(
            gemini_thinking_level("gemini-3-flash-preview", "minimal"),
            "MINIMAL"
        );
        // Gemini 3.8 Flash 不支持 minimal。
        assert_eq!(gemini_thinking_level("gemini-3.8-flash", "minimal"), "HIGH");
        // xhigh 只在 Gemini 4 Neon/Hydrogen 可用。
        assert_eq!(gemini_thinking_level("gemini-4-carbon", "xhigh"), "HIGH");
        assert_eq!(
            gemini_thinking_level("models/gemini-4-neon", "xhigh"),
            "XHIGH"
        );
        // 图像模型只有 minimal / high。
        assert_eq!(
            gemini_thinking_level("gemini-3.1-flash-lite-image", "minimal"),
            "MINIMAL"
        );
        assert_eq!(
            gemini_thinking_level("gemini-3.1-flash-lite-image", "low"),
            "HIGH"
        );
        assert_eq!(
            gemini_thinking_level("gemini-3.1-flash-lite-image", "medium"),
            "HIGH"
        );
        // 官方表格未列出的图像型号只发所有型号都合法的 high。
        assert_eq!(
            gemini_thinking_level("gemini-3.1-flash-image", "minimal"),
            "HIGH"
        );
        assert_eq!(
            gemini_thinking_level("gemini-nano-banana-2.1", "medium"),
            "HIGH"
        );
        assert_eq!(
            gemini_thinking_level("gemini-nano-banana-2.1", "low"),
            "HIGH"
        );
        // 未在官方表格列出的图像型号（如 Nano Banana Pro）只发 high。
        assert_eq!(gemini_thinking_level("gemini-3-pro-image", "low"), "HIGH");
        assert_eq!(
            gemini_thinking_level("gemini-3-pro-image", "medium"),
            "HIGH"
        );
        // 官方表格未列出的型号只发所有型号都合法的 high。
        assert_eq!(gemini_thinking_level("gemini-3.7-flash", "low"), "HIGH");
        assert_eq!(gemini_thinking_level("gemini-3.7-flash", "minimal"), "HIGH");
        assert_eq!(gemini_thinking_level("gemini-3.7-flash", "medium"), "HIGH");
        // Gemini 3.5 Flash-Lite / 3.6 Flash 支持全部四个档位。
        assert_eq!(
            gemini_thinking_level("gemini-3.5-flash-lite", "minimal"),
            "MINIMAL"
        );
        assert_eq!(
            gemini_thinking_level("gemini-3.6-flash", "medium"),
            "MEDIUM"
        );
    }

    #[test]
    fn supported_thinking_efforts_match_gemini_capabilities() {
        assert_eq!(
            supported_thinking_efforts("gemini-3-pro-preview"),
            vec![("low", "Low"), ("high", "High")]
        );
        assert_eq!(
            supported_thinking_efforts("gemini-3-flash-preview"),
            vec![
                ("minimal", "Minimal"),
                ("low", "Low"),
                ("medium", "Medium"),
                ("high", "High"),
            ]
        );
        assert_eq!(
            supported_thinking_efforts("gemini-4-neon"),
            vec![
                ("low", "Low"),
                ("medium", "Medium"),
                ("high", "High"),
                ("xhigh", "Extra High"),
            ]
        );
    }

    #[test]
    fn disabled_reasoning_omits_thinking_config() {
        let model = ModelSpec::new("gemini-3-pro-preview");

        let config = gemini_generation_config(&model, Some(99)).unwrap();

        assert_eq!(config["maxOutputTokens"], json!(99));
        assert!(config.get("thinkingConfig").is_none());
    }

    #[test]
    fn streamed_usage_is_merged_by_maximum_across_chunks() {
        let mut usage = Usage::default();
        merge_usage(
            &mut usage,
            gemini_usage(&json!({
                "promptTokenCount": 10,
                "candidatesTokenCount": 1,
                "totalTokenCount": 11
            })),
        );
        merge_usage(
            &mut usage,
            gemini_usage(&json!({
                "promptTokenCount": 10,
                "candidatesTokenCount": 3,
                "thoughtsTokenCount": 2,
                "cachedContentTokenCount": 5,
                "totalTokenCount": 15
            })),
        );

        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.context_input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(5));
        assert_eq!(usage.reasoning_tokens, Some(2));
        assert_eq!(usage.cache_read_tokens, Some(5));
        assert_eq!(usage.total_tokens, Some(15));
    }

    #[test]
    fn empty_or_model_first_history_is_rejected() {
        assert!(matches!(
            gemini_contents(&[]).unwrap_err(),
            Error::Protocol(message) if message.contains("no contents")
        ));
        let assistant = ProjectedMessage {
            message_id: "assistant-1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: "answer".into(),
                thinking: String::new(),
                replay_state: None,
                calls: Vec::new(),
            },
        };
        assert!(matches!(
            gemini_contents(&[assistant]).unwrap_err(),
            Error::Protocol(message) if message.contains("start with a user")
        ));
    }
}
