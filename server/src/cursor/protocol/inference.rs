use std::{collections::BTreeMap, io::Read};

use flate2::read::GzDecoder;
use prost::{Message, Oneof};
use prost_types::value::Kind;
use serde_json::{Map, Number, Value};

use crate::{Error, Result};

pub const MAX_DECOMPRESSED_REQUEST_BYTES: usize = 64 * 1024 * 1024;

pub const ROLE_UNSPECIFIED: i32 = 0;
pub const ROLE_USER: i32 = 1;
pub const ROLE_ASSISTANT: i32 = 2;
pub const ROLE_TOOL: i32 = 3;
pub const ROLE_SYSTEM: i32 = 4;

pub const ASSISTANT_PART_UNSPECIFIED: i32 = 0;
pub const ASSISTANT_PART_REASONING: i32 = 1;
pub const ASSISTANT_PART_TEXT: i32 = 2;
pub const ASSISTANT_PART_TOOL_CALL: i32 = 3;

pub const ENCODING_UNSPECIFIED: i32 = 0;
pub const ENCODING_ZSTD: i32 = 1;
pub const ENCODING_GZIP: i32 = 2;

pub const PURPOSE_UNSPECIFIED: i32 = 0;
pub const PURPOSE_CONTEXT_SUMMARIZATION: i32 = 1;
pub const PURPOSE_THINKING_NOTE: i32 = 2;
pub const PURPOSE_PROMPT_CACHE_REFILL: i32 = 3;
pub const PURPOSE_SIDE_INFERENCE: i32 = 4;

pub const ERROR_TYPE_UNSPECIFIED: i32 = 0;
pub const ERROR_TYPE_UNKNOWN: i32 = 1;
pub const ERROR_TYPE_INPUT_TOKEN_LIMIT: i32 = 2;
pub const ERROR_TYPE_OUTPUT_TOKEN_LIMIT: i32 = 3;
pub const ERROR_TYPE_RATE_LIMIT: i32 = 4;
pub const ERROR_TYPE_AUTHENTICATION: i32 = 5;
pub const ERROR_TYPE_PERMISSION: i32 = 6;
pub const ERROR_TYPE_OVERLOADED: i32 = 7;
pub const ERROR_TYPE_CONTENT_FILTER: i32 = 8;

pub const REFUSAL_UNSPECIFIED: i32 = 0;
pub const REFUSAL_CONFIG_MISMATCH: i32 = 1;

pub const CURSOR_RULE_SOURCE_USER: i32 = 2;

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceClientMessage {
    #[prost(
        oneof = "run_inference_client_message::Message",
        tags = "1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12"
    )]
    pub message: Option<run_inference_client_message::Message>,
    #[prost(uint64, tag = "100")]
    pub append_seq: u64,
}

pub mod run_inference_client_message {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Message {
        #[prost(message, tag = "1")]
        RunRequest(RunInferenceRunRequest),
        #[prost(message, tag = "2")]
        InvokeModel(RunInferenceInvokeModel),
        #[prost(message, tag = "3")]
        CancelInvocation(RunInferenceCancelInvocation),
        #[prost(message, tag = "4")]
        FinishRun(RunInferenceFinishRun),
        #[prost(message, tag = "5")]
        ClientHeartbeat(RunInferenceClientHeartbeat),
        #[prost(bytes, tag = "6")]
        AgentEvent(Vec<u8>),
        #[prost(message, tag = "7")]
        RunRequestLog(RunInferenceRunRequestLog),
        #[prost(message, tag = "9")]
        ResolveSubagentModels(RunInferenceResolveSubagentModels),
        #[prost(bytes, tag = "10")]
        ClientFirstCallTimings(Vec<u8>),
        #[prost(message, tag = "11")]
        DeltaBaseSeed(RunInferenceDeltaBaseSeed),
        #[prost(bytes, tag = "12")]
        Resume(Vec<u8>),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceRunRequest {
    #[prost(string, tag = "1")]
    pub conversation_id: String,
    #[prost(string, optional, tag = "2")]
    pub conversation_group_id: Option<String>,
    #[prost(message, optional, tag = "3")]
    pub requested_model: Option<InferenceRequestedModel>,
    #[prost(string, optional, tag = "5")]
    pub agent_mode: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub subagent_type_name: Option<String>,
    #[prost(message, repeated, tag = "7")]
    pub selected_subagent_models: Vec<InferenceRequestedModel>,
    #[prost(bool, optional, tag = "9")]
    pub is_summarize_action: Option<bool>,
    #[prost(string, optional, tag = "12")]
    pub previous_request_id: Option<String>,
    #[prost(string, optional, tag = "16")]
    pub turn_agent_mode: Option<String>,
    #[prost(bool, tag = "17")]
    pub supports_agent_loop_error: bool,
    #[prost(bool, tag = "18")]
    pub supports_delta_invocations: bool,
    #[prost(bool, tag = "20")]
    pub speculative_invocations: bool,
    #[prost(bool, tag = "21")]
    pub sends_client_first_call_timings: bool,
    #[prost(bool, tag = "22")]
    pub prewarm: bool,
    #[prost(bool, optional, tag = "25")]
    pub supports_model_handles: Option<bool>,
    #[prost(bool, tag = "26")]
    pub compresses_speculative_invocations: bool,
    #[prost(bool, tag = "27")]
    pub supports_delta_base_seeds: bool,
    #[prost(string, optional, tag = "28")]
    pub prompt_cache_key: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceInvokeModel {
    #[prost(string, tag = "1")]
    pub invocation_id: String,
    #[prost(message, optional, tag = "2")]
    pub request: Option<InferenceStreamRequest>,
    #[prost(int32, tag = "3")]
    pub purpose: i32,
    #[prost(message, optional, tag = "5")]
    pub delta_base: Option<RunInferenceDeltaBase>,
    #[prost(bytes = "vec", optional, tag = "6")]
    pub config_fingerprint: Option<Vec<u8>>,
    #[prost(message, optional, tag = "7")]
    pub compressed_request: Option<RunInferenceCompressedRequest>,
    #[prost(int32, tag = "8")]
    pub request_encoding_arm: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceCancelInvocation {
    #[prost(string, tag = "1")]
    pub invocation_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceFinishRun {
    #[prost(bool, tag = "1")]
    pub aborted: bool,
    #[prost(bool, optional, tag = "2")]
    pub turn_completed: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceClientHeartbeat {
    #[prost(uint64, tag = "2")]
    pub server_seq_acked: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceRunRequestLog {
    #[prost(bytes = "vec", tag = "1")]
    pub agent_run_request: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceResolveSubagentModels {
    #[prost(string, tag = "1")]
    pub resolution_id: String,
    #[prost(string, repeated, tag = "2")]
    pub requested_models: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceDeltaBase {
    #[prost(string, tag = "1")]
    pub invocation_id: String,
    #[prost(uint32, tag = "2")]
    pub message_count: u32,
    #[prost(bytes = "vec", tag = "3")]
    pub prefix_sha256: Vec<u8>,
    #[prost(bool, tag = "4")]
    pub reuse_tools: bool,
    #[prost(bytes = "vec", tag = "5")]
    pub request_sha256: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceDeltaBaseSeed {
    #[prost(string, tag = "1")]
    pub invocation_id: String,
    #[prost(message, optional, tag = "2")]
    pub request: Option<InferenceStreamRequest>,
    #[prost(message, optional, tag = "3")]
    pub compressed_request: Option<RunInferenceCompressedRequest>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceCompressedRequest {
    #[prost(int32, tag = "1")]
    pub encoding: i32,
    #[prost(uint32, tag = "2")]
    pub decoded_size: u32,
    #[prost(bytes = "vec", tag = "3")]
    pub data: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceServerMessage {
    #[prost(
        oneof = "run_inference_server_message::Message",
        tags = "1, 2, 3, 4, 5"
    )]
    pub message: Option<run_inference_server_message::Message>,
    #[prost(uint64, tag = "100")]
    pub seq: u64,
}

pub mod run_inference_server_message {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Message {
        #[prost(message, tag = "1")]
        Heartbeat(RunInferenceHeartbeat),
        #[prost(message, tag = "2")]
        RunReady(Box<RunInferenceRunReady>),
        #[prost(message, tag = "3")]
        InvocationResponse(RunInferenceInvocationResponse),
        #[prost(message, tag = "4")]
        InvocationEnd(RunInferenceInvocationEnd),
        #[prost(message, tag = "5")]
        SubagentModelsResolved(RunInferenceSubagentModelsResolved),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceHeartbeat {
    #[prost(bool, tag = "1")]
    pub accepts_speculative_invocations: bool,
    #[prost(bool, tag = "2")]
    pub accepts_compressed_speculative_invocations: bool,
    #[prost(uint64, tag = "3")]
    pub client_seq_acked: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceRunReady {
    #[prost(message, optional, tag = "1")]
    pub resolved_model: Option<InferenceRequestedModel>,
    #[prost(bool, tag = "2")]
    pub supports_self_summary: bool,
    #[prost(string, optional, tag = "3")]
    pub routed_model_display_name: Option<String>,
    #[prost(message, optional, tag = "4")]
    pub prompt_model_metadata: Option<RunInferencePromptModelMetadata>,
    #[prost(message, optional, tag = "5")]
    pub summarization: Option<RunInferenceSummarizationConfig>,
    #[prost(message, repeated, tag = "6")]
    pub non_file_rules: Vec<InferenceCursorRule>,
    #[prost(bool, tag = "7")]
    pub accepts_client_heartbeat: bool,
    #[prost(bool, tag = "8")]
    pub accepts_agent_events: bool,
    #[prost(bool, tag = "9")]
    pub kv_blob_telemetry_enabled: bool,
    #[prost(bool, tag = "10")]
    pub agent_run_request_log_requested: bool,
    #[prost(btree_map = "string, string", tag = "12")]
    pub metric_labels: BTreeMap<String, String>,
    #[prost(bool, tag = "13")]
    pub accepts_aborted_finish: bool,
    #[prost(bool, tag = "14")]
    pub accepts_subagent_model_resolution: bool,
    #[prost(bool, tag = "15")]
    pub accepts_tool_call_events: bool,
    #[prost(bool, tag = "16")]
    pub accepts_client_first_call_timings: bool,
    #[prost(bytes = "vec", tag = "17")]
    pub config_fingerprint: Vec<u8>,
    #[prost(bool, tag = "18")]
    pub accepts_delta_invocations: bool,
    #[prost(message, optional, tag = "19")]
    pub request_compression: Option<RunInferenceRequestCompression>,
    #[prost(string, optional, tag = "21")]
    pub self_summary_flavor: Option<String>,
    #[prost(bool, tag = "22")]
    pub self_summary_include_transcript: bool,
    #[prost(bool, tag = "23")]
    pub accepts_client_first_call_timings_on_heartbeat: bool,
    #[prost(bool, tag = "24")]
    pub routing_conversation_unread: bool,
    #[prost(bool, tag = "27")]
    pub accepts_delta_base_seeds: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceRequestCompression {
    #[prost(int32, repeated, tag = "1")]
    pub encodings: Vec<i32>,
    #[prost(uint32, tag = "2")]
    pub max_decoded_bytes: u32,
    #[prost(uint32, tag = "3")]
    pub treatment_percent: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceCursorRule {
    #[prost(string, tag = "1")]
    pub full_path: String,
    #[prost(string, tag = "2")]
    pub content: String,
    #[prost(message, optional, tag = "3")]
    pub r#type: Option<InferenceCursorRuleType>,
    #[prost(int32, tag = "4")]
    pub source: i32,
    #[prost(string, optional, tag = "5")]
    pub git_remote_origin: Option<String>,
    #[prost(bool, optional, tag = "18")]
    pub is_saved_user_rule: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceCursorRuleType {
    #[prost(oneof = "inference_cursor_rule_type::Type", tags = "1")]
    pub r#type: Option<inference_cursor_rule_type::Type>,
}

pub mod inference_cursor_rule_type {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Type {
        #[prost(message, tag = "1")]
        Global(InferenceCursorRuleTypeGlobal),
    }
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct InferenceCursorRuleTypeGlobal {}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferencePromptModelMetadata {
    #[prost(string, tag = "1")]
    pub vendor: String,
    #[prost(string, tag = "2")]
    pub prompt_version: String,
    #[prost(bool, tag = "3")]
    pub is_sonnet45: bool,
    #[prost(bool, tag = "4")]
    pub is_gemini3: bool,
    #[prost(bool, tag = "5")]
    pub is_gpt51: bool,
    #[prost(bool, tag = "6")]
    pub is_gpt52: bool,
    #[prost(bool, tag = "7")]
    pub is_gpt5: bool,
    #[prost(bool, tag = "8")]
    pub is_gpt55: bool,
    #[prost(bool, tag = "9")]
    pub is_gpt56: bool,
    #[prost(bool, tag = "10")]
    pub is_sonnet4: bool,
    #[prost(bool, tag = "11")]
    pub is_codex_family: bool,
    #[prost(bool, tag = "12")]
    pub is_gpt54: bool,
    #[prost(bool, tag = "13")]
    pub is_gpt52_codex: bool,
    #[prost(bool, tag = "14")]
    pub is_gpt53_codex: bool,
    #[prost(bool, tag = "15")]
    pub is_gpt53_codex_spark: bool,
    #[prost(bool, tag = "16")]
    pub is_claude_4x: bool,
    #[prost(bool, tag = "17")]
    pub is_opus45: bool,
    #[prost(bool, tag = "18")]
    pub is_opus46: bool,
    #[prost(bool, tag = "19")]
    pub is_opus48: bool,
    #[prost(bool, tag = "20")]
    pub is_opus5: bool,
    #[prost(bool, tag = "21")]
    pub is_fable5: bool,
    #[prost(bool, tag = "22")]
    pub is_fruitcake: bool,
    #[prost(bool, tag = "23")]
    pub is_gpt5_family: bool,
    #[prost(bool, tag = "24")]
    pub is_composer1: bool,
    #[prost(bool, tag = "25")]
    pub is_composer15: bool,
    #[prost(bool, tag = "26")]
    pub is_composer2: bool,
    #[prost(bool, tag = "27")]
    pub is_composer_matterhorn: bool,
    #[prost(bool, tag = "28")]
    pub is_grok45_product_prompt: bool,
    #[prost(bool, tag = "29")]
    pub is_raw_training_slug: bool,
    #[prost(string, optional, tag = "30")]
    pub reasoning_effort: Option<String>,
    #[prost(bool, tag = "31")]
    pub use_dsv3_harness: bool,
    #[prost(int32, optional, tag = "32")]
    pub agent_token_limit: Option<i32>,
    #[prost(int32, optional, tag = "33")]
    pub estimated_cache_ttl_ms: Option<i32>,
    #[prost(bool, tag = "34")]
    pub is_grok46_product_prompt: bool,
    #[prost(string, tag = "35")]
    pub persona: String,
    #[prost(btree_map = "string, message", tag = "36")]
    pub feature_flags: BTreeMap<String, RunInferenceFlagValue>,
    #[prost(int32, optional, tag = "38")]
    pub progress_reminder_threshold: Option<i32>,
    #[prost(string, optional, tag = "39")]
    pub effort_level: Option<String>,
    #[prost(bool, tag = "40")]
    pub supports_assistant_message_prefill: bool,
    #[prost(bool, tag = "41")]
    pub enable_line_numbers: bool,
    #[prost(bool, tag = "42")]
    pub use_sparse_read_line_numbers: bool,
    #[prost(bool, tag = "43")]
    pub is_fable51: bool,
    #[prost(string, tag = "44")]
    pub self_identity_name: String,
    #[prost(bool, optional, tag = "45")]
    pub dsv3_is_thinking: Option<bool>,
    #[prost(message, repeated, tag = "46")]
    pub agent_mode_configs: Vec<RunInferenceAgentModeConfig>,
    #[prost(bool, optional, tag = "47")]
    pub use_new_plan_mode_prompts: Option<bool>,
    #[prost(message, optional, tag = "48")]
    pub ask_question_config: Option<RunInferenceAskQuestionConfig>,
    #[prost(message, optional, tag = "49")]
    pub subagent_model_config: Option<RunInferenceSubagentModelConfig>,
    #[prost(bool, tag = "50")]
    pub is_opus55: bool,
    #[prost(bool, optional, tag = "52")]
    pub enable_semantic_search: Option<bool>,
    #[prost(bool, optional, tag = "54")]
    pub smart_mode_classifier_mode: Option<bool>,
    #[prost(bool, optional, tag = "55")]
    pub smart_mode_classifier_shadow_mode: Option<bool>,
    #[prost(bool, optional, tag = "58")]
    pub stamp_image_content_sha256: Option<bool>,
    #[prost(bool, tag = "62")]
    pub is_plan_sharing_capability: bool,
    #[prost(bool, tag = "63")]
    pub is_mode_selection_prompt_capability: bool,
    #[prost(bool, tag = "64")]
    pub is_direct_prose_and_delivery_guidance_capability: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceFlagValue {
    #[prost(oneof = "run_inference_flag_value::Value", tags = "1, 2, 3")]
    pub value: Option<run_inference_flag_value::Value>,
}

pub mod run_inference_flag_value {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Value {
        #[prost(bool, tag = "1")]
        BoolValue(bool),
        #[prost(double, tag = "2")]
        NumberValue(f64),
        #[prost(string, tag = "3")]
        StringValue(String),
    }
}

impl RunInferenceFlagValue {
    pub fn boolean(value: bool) -> Self {
        Self {
            value: Some(run_inference_flag_value::Value::BoolValue(value)),
        }
    }

    pub fn number(value: f64) -> Self {
        Self {
            value: Some(run_inference_flag_value::Value::NumberValue(value)),
        }
    }

    pub fn string(value: impl Into<String>) -> Self {
        Self {
            value: Some(run_inference_flag_value::Value::StringValue(value.into())),
        }
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceAgentModeConfig {
    #[prost(string, tag = "1")]
    pub mode_id: String,
    #[prost(bool, tag = "2")]
    pub enable_ask_question_tool: bool,
    #[prost(message, optional, tag = "3")]
    pub switch_mode_tool_config: Option<RunInferenceSwitchModeToolConfig>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceSwitchModeToolConfig {
    #[prost(string, repeated, tag = "1")]
    pub target_modes: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceAskQuestionConfig {
    #[prost(string, tag = "1")]
    pub tool_name: String,
    #[prost(bool, tag = "2")]
    pub auto_reject_first: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceSubagentModelConfig {
    #[prost(string, tag = "1")]
    pub force_policy: String,
    #[prost(string, optional, tag = "2")]
    pub force_model_id: Option<String>,
    #[prost(bool, tag = "3")]
    pub parent_max_mode: bool,
    #[prost(message, repeated, tag = "4")]
    pub models: Vec<RunInferenceSubagentModelPolicy>,
    #[prost(message, repeated, tag = "5")]
    pub overrides: Vec<RunInferenceResolvedSubagentModelOverride>,
    #[prost(bool, tag = "6")]
    pub task_tool_omitted: bool,
    #[prost(string, tag = "7")]
    pub parent_requested_model_name: String,
    #[prost(message, repeated, tag = "8")]
    pub parent_model_parameters: Vec<InferenceModelParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceSubagentModelPolicy {
    #[prost(string, tag = "1")]
    pub slug: String,
    #[prost(bool, tag = "2")]
    pub advertised: bool,
    #[prost(bool, tag = "3")]
    pub valid: bool,
    #[prost(bool, tag = "4")]
    pub blocked: bool,
    #[prost(bool, tag = "5")]
    pub requires_max_mode: bool,
    #[prost(double, tag = "6")]
    pub representative_cost_dollars: f64,
    #[prost(string, repeated, tag = "7")]
    pub legacy_aliases: Vec<String>,
    #[prost(bool, tag = "8")]
    pub turned_off_by_user: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceResolvedSubagentModelOverride {
    #[prost(string, tag = "1")]
    pub subagent_type: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(string, optional, tag = "3")]
    pub model_id: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceSubagentModelsResolved {
    #[prost(string, tag = "1")]
    pub resolution_id: String,
    #[prost(message, repeated, tag = "2")]
    pub models: Vec<RunInferenceResolvedSubagentModel>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceResolvedSubagentModel {
    #[prost(string, tag = "1")]
    pub requested: String,
    #[prost(string, optional, tag = "2")]
    pub resolved_slug: Option<String>,
    #[prost(message, optional, tag = "3")]
    pub policy: Option<RunInferenceSubagentModelPolicy>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceSummarizationConfig {
    #[prost(message, optional, tag = "1")]
    pub model: Option<InferenceRequestedModel>,
    #[prost(bool, tag = "2")]
    pub is_fallback_to_main_model: bool,
    #[prost(int32, tag = "3")]
    pub max_prompt_chars: i32,
    #[prost(message, optional, tag = "4")]
    pub background: Option<RunInferenceBackgroundSummarizationConfig>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceBackgroundSummarizationConfig {
    #[prost(int32, optional, tag = "1")]
    pub unused_tokens_threshold_to_start: Option<i32>,
    #[prost(double, optional, tag = "2")]
    pub unused_percent_tokens_threshold_to_start: Option<f64>,
    #[prost(int32, optional, tag = "3")]
    pub unused_tokens_threshold_to_persist: Option<i32>,
    #[prost(double, optional, tag = "4")]
    pub unused_percent_tokens_threshold_to_persist: Option<f64>,
    #[prost(bool, tag = "5")]
    pub require_trigger_threshold_for_mid_loop_persist: bool,
    #[prost(bool, tag = "6")]
    pub discard_on_error: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceInvocationResponse {
    #[prost(string, tag = "1")]
    pub invocation_id: String,
    #[prost(message, optional, tag = "2")]
    pub response: Option<InferenceStreamResponse>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceInvocationEnd {
    #[prost(string, tag = "1")]
    pub invocation_id: String,
    #[prost(message, optional, tag = "2")]
    pub error: Option<RunInferenceInvocationError>,
    #[prost(int32, optional, tag = "3")]
    pub delta_refused: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceInvocationError {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(message, repeated, tag = "3")]
    pub details: Vec<RunInferenceErrorDetail>,
    #[prost(int32, tag = "4")]
    pub refusal: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunInferenceErrorDetail {
    #[prost(string, tag = "1")]
    pub r#type: String,
    #[prost(bytes = "vec", tag = "2")]
    pub value: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceStreamRequest {
    #[prost(message, repeated, tag = "1")]
    pub messages: Vec<InferenceCoreMessage>,
    #[prost(message, repeated, tag = "2")]
    pub tools: Vec<InferenceAgentTool>,
    #[prost(message, repeated, tag = "3")]
    pub provider_defined_tools: Vec<InferenceNamedProviderDefinedTool>,
    #[prost(message, optional, tag = "4")]
    pub model_config: Option<InferenceModelConfig>,
    #[prost(string, optional, tag = "5")]
    pub model_id: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub invocation_id: Option<String>,
    #[prost(message, optional, tag = "7")]
    pub requested_model: Option<InferenceRequestedModel>,
    #[prost(string, optional, tag = "8")]
    pub conversation_id: Option<String>,
    #[prost(string, repeated, tag = "9")]
    pub accepted_unadvertised_tool_names: Vec<String>,
    #[prost(string, optional, tag = "12")]
    pub conversation_group_id: Option<String>,
    #[prost(string, optional, tag = "13")]
    pub parent_request_id: Option<String>,
    #[prost(string, optional, tag = "16")]
    pub subagent_type: Option<String>,
    #[prost(int32, optional, tag = "17")]
    pub compaction_epoch: Option<i32>,
    #[prost(int32, optional, tag = "26")]
    pub system_static_prefix_length: Option<i32>,
    #[prost(int32, optional, tag = "31")]
    pub shared_tool_prefix_count: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceModelConfig {
    #[prost(int32, optional, tag = "1")]
    pub max_tokens: Option<i32>,
    #[prost(float, optional, tag = "2")]
    pub temperature: Option<f32>,
    #[prost(float, optional, tag = "3")]
    pub top_p: Option<f32>,
    #[prost(string, repeated, tag = "4")]
    pub stop_sequences: Vec<String>,
    #[prost(int32, optional, tag = "5")]
    pub top_k: Option<i32>,
    #[prost(bool, optional, tag = "7")]
    pub continue_final_message: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceCoreMessage {
    #[prost(int32, tag = "1")]
    pub role: i32,
    #[prost(oneof = "inference_core_message::Content", tags = "2, 3, 6")]
    pub content: Option<inference_core_message::Content>,
    #[prost(message, repeated, tag = "4")]
    pub tool_calls: Vec<InferenceToolCall>,
    #[prost(message, repeated, tag = "7")]
    pub reasoning_parts: Vec<InferenceReasoningPart>,
    #[prost(string, optional, tag = "8")]
    pub model_provider_message_id: Option<String>,
    #[prost(string, optional, tag = "9")]
    pub openai_phase: Option<String>,
    #[prost(bool, optional, tag = "10")]
    pub openai_phase_null: Option<bool>,
    #[prost(bool, optional, tag = "13")]
    pub cursor_is_summary: Option<bool>,
    #[prost(int32, repeated, tag = "16")]
    pub assistant_part_order: Vec<i32>,
    #[prost(string, repeated, tag = "17")]
    pub assistant_text_parts: Vec<String>,
    #[prost(string, optional, tag = "18")]
    pub anthropic_native_content: Option<String>,
    #[prost(string, optional, tag = "19")]
    pub lineage_tag: Option<String>,
    #[prost(string, optional, tag = "20")]
    pub cursor_request_id: Option<String>,
    #[prost(bool, optional, tag = "21")]
    pub cursor_skip_prompt_cache: Option<bool>,
    #[prost(string, optional, tag = "22")]
    pub cursor_output_effort: Option<String>,
    #[prost(string, optional, tag = "23")]
    pub anthropic_thinking_prefix_digest: Option<String>,
}

pub mod inference_core_message {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Content {
        #[prost(string, tag = "2")]
        Text(String),
        #[prost(message, tag = "3")]
        Parts(InferenceContentParts),
        #[prost(message, tag = "6")]
        ToolContent(InferenceToolResultContent),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceContentParts {
    #[prost(message, repeated, tag = "1")]
    pub parts: Vec<InferenceContentPart>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceContentPart {
    #[prost(oneof = "inference_content_part::Part", tags = "1, 2, 3")]
    pub part: Option<inference_content_part::Part>,
}

pub mod inference_content_part {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Part {
        #[prost(message, tag = "1")]
        Text(InferenceTextPart),
        #[prost(message, tag = "2")]
        Image(InferenceImagePart),
        #[prost(message, tag = "3")]
        File(InferenceFilePart),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceTextPart {
    #[prost(string, tag = "1")]
    pub text: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceImagePart {
    #[prost(string, tag = "1")]
    pub data: String,
    #[prost(string, optional, tag = "2")]
    pub mime_type: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceFilePart {
    #[prost(string, tag = "1")]
    pub data: String,
    #[prost(string, tag = "2")]
    pub media_type: String,
    #[prost(string, optional, tag = "3")]
    pub filename: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceToolResultContent {
    #[prost(message, repeated, tag = "1")]
    pub parts: Vec<InferenceToolResultPart>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceToolResultPart {
    #[prost(string, tag = "1")]
    pub tool_call_id: String,
    #[prost(string, tag = "2")]
    pub tool_name: String,
    #[prost(message, optional, tag = "3")]
    pub result: Option<prost_types::Value>,
    #[prost(bool, tag = "4")]
    pub is_error: bool,
    #[prost(message, repeated, tag = "5")]
    pub experimental_content: Vec<InferenceContentPart>,
    #[prost(bool, optional, tag = "7")]
    pub cursor_tool_call_is_error: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceToolCall {
    #[prost(string, tag = "1")]
    pub tool_call_id: String,
    #[prost(string, tag = "2")]
    pub tool_name: String,
    #[prost(message, optional, tag = "3")]
    pub args: Option<prost_types::Struct>,
    #[prost(string, optional, tag = "4")]
    pub raw_tool_call_args: Option<String>,
    #[prost(string, optional, tag = "5")]
    pub gemini_thought_signature: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub gemini_thought_signature_model_name: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceReasoningPart {
    #[prost(bool, tag = "1")]
    pub is_redacted: bool,
    #[prost(string, tag = "2")]
    pub text: String,
    #[prost(string, optional, tag = "3")]
    pub signature: Option<String>,
    #[prost(string, optional, tag = "4")]
    pub redacted_data: Option<String>,
    #[prost(string, optional, tag = "5")]
    pub model_name: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub lineage_tag: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceAgentTool {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub description: String,
    #[prost(message, optional, tag = "3")]
    pub parameters: Option<prost_types::Struct>,
    #[prost(message, optional, tag = "4")]
    pub custom_tool_format: Option<InferenceCustomToolFormat>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceCustomToolFormat {
    #[prost(string, tag = "1")]
    pub r#type: String,
    #[prost(string, tag = "2")]
    pub definition: String,
    #[prost(string, tag = "3")]
    pub syntax: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceNamedProviderDefinedTool {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub id: String,
    #[prost(string, tag = "3")]
    pub r#type: String,
    #[prost(message, optional, tag = "4")]
    pub options: Option<prost_types::Struct>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceRequestedModel {
    #[prost(string, tag = "1")]
    pub model_id: String,
    #[prost(bool, tag = "2")]
    pub max_mode: bool,
    #[prost(message, repeated, tag = "3")]
    pub parameters: Vec<InferenceModelParameterValue>,
    #[prost(bool, tag = "4")]
    pub built_in_model: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceModelParameterValue {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceStreamResponse {
    #[prost(
        oneof = "inference_stream_response::Response",
        tags = "1, 2, 3, 4, 5, 6, 7, 8, 9"
    )]
    pub response: Option<inference_stream_response::Response>,
}

pub mod inference_stream_response {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Response {
        #[prost(message, tag = "1")]
        TextPart(InferenceTextStreamPart),
        #[prost(message, tag = "2")]
        ToolCallPart(InferenceToolCallStreamPart),
        #[prost(message, tag = "3")]
        Usage(InferenceUsageInfo),
        #[prost(message, tag = "4")]
        ResponseInfo(InferenceResponseInfo),
        #[prost(message, tag = "5")]
        ExtendedUsage(InferenceExtendedUsageInfo),
        #[prost(message, tag = "6")]
        ProviderMetadata(InferenceProviderMetadataInfo),
        #[prost(message, tag = "7")]
        InvocationId(InferenceInvocationIdInfo),
        #[prost(message, tag = "8")]
        Error(InferenceStreamError),
        #[prost(message, tag = "9")]
        ThinkingPart(InferenceThinkingStreamPart),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceTextStreamPart {
    #[prost(string, tag = "1")]
    pub text: String,
    #[prost(bool, tag = "2")]
    pub is_final: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceToolCallStreamPart {
    #[prost(string, tag = "1")]
    pub tool_call_id: String,
    #[prost(string, tag = "2")]
    pub tool_name: String,
    #[prost(string, tag = "3")]
    pub args: String,
    #[prost(bool, tag = "4")]
    pub is_complete: bool,
    #[prost(int32, optional, tag = "5")]
    pub tool_index: Option<i32>,
    #[prost(string, optional, tag = "6")]
    pub call_signature: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceUsageInfo {
    #[prost(int32, tag = "1")]
    pub prompt_tokens: i32,
    #[prost(int32, tag = "2")]
    pub completion_tokens: i32,
    #[prost(int32, optional, tag = "3")]
    pub total_tokens: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceExtendedUsageInfo {
    #[prost(int32, tag = "1")]
    pub input_tokens: i32,
    #[prost(int32, tag = "2")]
    pub output_tokens: i32,
    #[prost(int32, tag = "3")]
    pub cache_read_tokens: i32,
    #[prost(int32, tag = "4")]
    pub cache_write_tokens: i32,
    #[prost(int32, tag = "5")]
    pub max_tokens: i32,
    #[prost(int32, optional, tag = "6")]
    pub reasoning_tokens: Option<i32>,
    #[prost(int32, optional, tag = "7")]
    pub context_input_tokens: Option<i32>,
    #[prost(int32, optional, tag = "8")]
    pub analytics_reasoning_tokens: Option<i32>,
    #[prost(int32, optional, tag = "9")]
    pub analytics_reasoning_tokens_outside_output: Option<i32>,
    #[prost(int32, optional, tag = "10")]
    pub analytics_cache_write_tokens: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceProviderMetadataInfo {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<prost_types::Struct>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceInvocationIdInfo {
    #[prost(string, tag = "1")]
    pub invocation_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceStreamError {
    #[prost(string, tag = "1")]
    pub message: String,
    #[prost(string, tag = "2")]
    pub code: String,
    #[prost(bool, tag = "3")]
    pub is_input_token_limit_error: bool,
    #[prost(bool, tag = "4")]
    pub is_output_token_limit_error: bool,
    #[prost(int32, tag = "5")]
    pub error_type: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceThinkingStreamPart {
    #[prost(string, tag = "1")]
    pub text: String,
    #[prost(string, optional, tag = "2")]
    pub signature: Option<String>,
    #[prost(bool, tag = "3")]
    pub is_final: bool,
    #[prost(bool, optional, tag = "4")]
    pub is_already_summarized: Option<bool>,
    #[prost(string, optional, tag = "5")]
    pub model_name: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub redacted_data: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceResponseInfo {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub model: String,
    #[prost(int64, tag = "3")]
    pub created_at: i64,
    #[prost(message, repeated, tag = "4")]
    pub messages: Vec<InferenceResponseMessage>,
    #[prost(string, optional, tag = "5")]
    pub error_message: Option<String>,
    #[prost(bool, optional, tag = "7")]
    pub supports_self_summary: Option<bool>,
    #[prost(int32, optional, tag = "8")]
    pub early_compaction_context_token_threshold: Option<i32>,
    #[prost(string, optional, tag = "9")]
    pub self_summary_flavor: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InferenceResponseMessage {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(int32, tag = "2")]
    pub role: i32,
    #[prost(string, optional, tag = "3")]
    pub content: Option<String>,
    #[prost(message, repeated, tag = "4")]
    pub tool_calls: Vec<InferenceToolCall>,
    #[prost(message, optional, tag = "5")]
    pub tool_result: Option<InferenceToolResultContent>,
    #[prost(message, repeated, tag = "6")]
    pub reasoning_parts: Vec<InferenceReasoningPart>,
    #[prost(string, optional, tag = "7")]
    pub model_provider_message_id: Option<String>,
    #[prost(string, optional, tag = "8")]
    pub openai_phase: Option<String>,
    #[prost(bool, optional, tag = "9")]
    pub openai_phase_null: Option<bool>,
    #[prost(int32, repeated, tag = "10")]
    pub assistant_part_order: Vec<i32>,
    #[prost(string, repeated, tag = "11")]
    pub assistant_text_parts: Vec<String>,
    #[prost(string, optional, tag = "12")]
    pub anthropic_native_content: Option<String>,
    #[prost(string, optional, tag = "13")]
    pub lineage_tag: Option<String>,
    #[prost(string, optional, tag = "14")]
    pub anthropic_thinking_prefix_digest: Option<String>,
}

pub fn decode_stream_request(
    direct: Option<InferenceStreamRequest>,
    compressed: Option<&RunInferenceCompressedRequest>,
) -> Result<Option<InferenceStreamRequest>> {
    if let Some(req) = direct {
        return Ok(Some(req));
    }
    let Some(comp) = compressed else {
        return Ok(None);
    };
    if comp.decoded_size as usize > MAX_DECOMPRESSED_REQUEST_BYTES {
        return Err(Error::Protocol(format!(
            "compressed inference request exceeds size limit: {}",
            comp.decoded_size
        )));
    }
    let raw = match comp.encoding {
        ENCODING_ZSTD => decode_zstd_limited(&comp.data, MAX_DECOMPRESSED_REQUEST_BYTES)?,
        ENCODING_GZIP => decode_gzip_limited(&comp.data, MAX_DECOMPRESSED_REQUEST_BYTES)?,
        other => {
            return Err(Error::Protocol(format!(
                "unsupported inference request compression encoding {other}"
            )));
        }
    };
    InferenceStreamRequest::decode(raw.as_slice())
        .map(Some)
        .map_err(|error| Error::Protocol(format!("decode InferenceStreamRequest failed: {error}")))
}

fn decode_zstd_limited(data: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(data)
        .map_err(|error| Error::Protocol(format!("init zstd decoder failed: {error}")))?;
    read_limited(decoder, max_bytes, "zstd")
}

fn decode_gzip_limited(data: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    read_limited(GzDecoder::new(data), max_bytes, "gzip")
}

fn read_limited<R: Read>(reader: R, max_bytes: usize, kind: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    reader
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|error| Error::Protocol(format!("decompress {kind} request failed: {error}")))?;
    if out.len() > max_bytes {
        return Err(Error::Protocol(format!(
            "decompressed {kind} request exceeded limit of {max_bytes} bytes"
        )));
    }
    Ok(out)
}

pub fn prost_struct_to_json(value: &prost_types::Struct) -> Value {
    let mut out = Map::new();
    for (key, item) in &value.fields {
        out.insert(key.clone(), prost_value_to_json(item));
    }
    Value::Object(out)
}

pub fn prost_value_to_json(value: &prost_types::Value) -> Value {
    match &value.kind {
        Some(Kind::NullValue(_)) | None => Value::Null,
        Some(Kind::NumberValue(number)) => {
            if number.is_finite()
                && number.fract() == 0.0
                && *number >= (i64::MIN as f64)
                && *number <= (i64::MAX as f64)
            {
                let as_i64 = *number as i64;
                if (as_i64 as f64) == *number {
                    return Value::Number(Number::from(as_i64));
                }
            }
            Number::from_f64(*number)
                .map(Value::Number)
                .unwrap_or(Value::Null)
        }
        Some(Kind::StringValue(text)) => Value::String(text.clone()),
        Some(Kind::BoolValue(boolean)) => Value::Bool(*boolean),
        Some(Kind::StructValue(structure)) => prost_struct_to_json(structure),
        Some(Kind::ListValue(list)) => {
            Value::Array(list.values.iter().map(prost_value_to_json).collect())
        }
    }
}

pub fn json_to_prost_struct(value: &Value) -> prost_types::Struct {
    let mut fields = BTreeMap::new();
    if let Value::Object(map) = value {
        for (key, item) in map {
            fields.insert(key.clone(), json_to_prost_value(item));
        }
    }
    prost_types::Struct { fields }
}

pub fn json_to_prost_value(value: &Value) -> prost_types::Value {
    let kind = match value {
        Value::Null => Kind::NullValue(0),
        Value::Bool(boolean) => Kind::BoolValue(*boolean),
        Value::Number(number) => Kind::NumberValue(number.as_f64().unwrap_or(0.0)),
        Value::String(text) => Kind::StringValue(text.clone()),
        Value::Array(items) => Kind::ListValue(prost_types::ListValue {
            values: items.iter().map(json_to_prost_value).collect(),
        }),
        Value::Object(_) => Kind::StructValue(json_to_prost_struct(value)),
    };
    prost_types::Value { kind: Some(kind) }
}

pub fn normalize_tool_schema(value: Value) -> Value {
    let unwrapped = match value {
        Value::Object(mut map) => {
            if let Some(inner) = map.remove("jsonSchema") {
                if inner.is_object() {
                    inner
                } else {
                    Value::Object(map)
                }
            } else {
                Value::Object(map)
            }
        }
        other => other,
    };
    normalize_schema_numbers(unwrapped)
}

fn normalize_schema_numbers(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut normalized = Map::with_capacity(map.len());
            for (key, val) in map {
                let next = match val {
                    Value::Number(number) if is_integer_schema_key(&key) => {
                        coerce_integer_number(number)
                    }
                    other => normalize_schema_numbers(other),
                };
                normalized.insert(key, next);
            }
            Value::Object(normalized)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(normalize_schema_numbers).collect())
        }
        other => other,
    }
}

fn is_integer_schema_key(key: &str) -> bool {
    matches!(
        key,
        "minItems"
            | "maxItems"
            | "minLength"
            | "maxLength"
            | "minProperties"
            | "maxProperties"
            | "minimum"
            | "maximum"
            | "exclusiveMinimum"
            | "exclusiveMaximum"
            | "multipleOf"
    )
}

fn coerce_integer_number(number: Number) -> Value {
    if number.is_i64() || number.is_u64() {
        return Value::Number(number);
    }
    if let Some(float) = number.as_f64() {
        if float.is_finite() && float.fract() == 0.0 {
            let as_i64 = float as i64;
            if (as_i64 as f64) == float {
                return Value::Number(Number::from(as_i64));
            }
        }
    }
    Value::Number(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_zstd_and_gzip_stream_requests() {
        let request = InferenceStreamRequest {
            messages: vec![InferenceCoreMessage {
                role: ROLE_SYSTEM,
                content: Some(inference_core_message::Content::Text(
                    "system prompt".into(),
                )),
                ..Default::default()
            }],
            model_id: Some("claude-opus".into()),
            conversation_id: Some("conv-1".into()),
            ..Default::default()
        };
        let encoded = request.encode_to_vec();

        let zstd_payload = zstd::stream::encode_all(encoded.as_slice(), 3).expect("zstd encode");
        let zstd_decoded = decode_stream_request(
            None,
            Some(&RunInferenceCompressedRequest {
                encoding: ENCODING_ZSTD,
                decoded_size: encoded.len() as u32,
                data: zstd_payload,
            }),
        )
        .expect("zstd decode")
        .expect("decoded");
        assert_eq!(zstd_decoded, request);

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, &encoded).expect("gzip write");
        let gzip_payload = encoder.finish().expect("gzip finish");
        let gzip_decoded = decode_stream_request(
            None,
            Some(&RunInferenceCompressedRequest {
                encoding: ENCODING_GZIP,
                decoded_size: encoded.len() as u32,
                data: gzip_payload,
            }),
        )
        .expect("gzip decode")
        .expect("decoded");
        assert_eq!(gzip_decoded, request);
    }

    #[test]
    fn unwraps_json_schema_and_normalizes_integer_constraints() {
        let raw = serde_json::json!({
            "jsonSchema": {
                "type": "object",
                "properties": {
                    "items": {
                        "type": "array",
                        "minItems": 1.0,
                        "maxItems": 10.0
                    }
                }
            }
        });
        let prost_struct = json_to_prost_struct(&raw);
        let roundtrip = normalize_tool_schema(prost_struct_to_json(&prost_struct));
        assert_eq!(roundtrip["type"], "object");
        assert_eq!(roundtrip["properties"]["items"]["minItems"], 1);
        assert!(roundtrip["properties"]["items"]["minItems"].is_i64());
        assert_eq!(roundtrip["properties"]["items"]["maxItems"], 10);
    }

    #[test]
    fn roundtrips_run_inference_client_and_server_envelopes() {
        let client = RunInferenceClientMessage {
            message: Some(run_inference_client_message::Message::RunRequest(
                RunInferenceRunRequest {
                    conversation_id: "conv-a".into(),
                    requested_model: Some(InferenceRequestedModel {
                        model_id: "my-byok".into(),
                        max_mode: false,
                        parameters: vec![],
                        built_in_model: false,
                    }),
                    agent_mode: Some("agent".into()),
                    ..Default::default()
                },
            )),
            append_seq: 1,
        };
        let bytes = client.encode_to_vec();
        let decoded = RunInferenceClientMessage::decode(bytes.as_slice()).expect("decode client");
        assert_eq!(decoded, client);

        let server = RunInferenceServerMessage {
            message: Some(run_inference_server_message::Message::InvocationResponse(
                RunInferenceInvocationResponse {
                    invocation_id: "inv-1".into(),
                    response: Some(InferenceStreamResponse {
                        response: Some(inference_stream_response::Response::TextPart(
                            InferenceTextStreamPart {
                                text: "hello".into(),
                                is_final: false,
                            },
                        )),
                    }),
                },
            )),
            seq: 2,
        };
        let server_bytes = server.encode_to_vec();
        let server_decoded =
            RunInferenceServerMessage::decode(server_bytes.as_slice()).expect("decode server");
        assert_eq!(server_decoded, server);
    }
}
