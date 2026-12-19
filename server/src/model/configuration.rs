//! Defines model and provider configuration.
use std::{collections::HashSet, fmt, str::FromStr};

use axum::http::HeaderValue;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

pub const OPENAI_RESPONSES_ENDPOINT: &str = "/v1/responses";
pub const OPENAI_CHAT_ENDPOINT: &str = "/v1/chat/completions";

const MAX_BACKUP_API_KEYS: usize = 16;
const MAX_BACKUP_API_KEY_BYTES: usize = 4096;
const MAX_CONCURRENCY_PER_KEY: u32 = 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum ProviderType {
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "gemini")]
    Gemini,
    /// 插件执行的调用;协议细节在插件内部,核心只按统一事件流记录。
    #[serde(rename = "plugin")]
    Plugin,
}

impl ProviderType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Plugin => "plugin",
        }
    }
}

impl fmt::Display for ProviderType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ProviderType {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "openai-chat" => Ok(Self::OpenAiChat),
            "openai-responses" => Ok(Self::OpenAiResponses),
            "anthropic" => Ok(Self::Anthropic),
            "gemini" => Ok(Self::Gemini),
            "plugin" => Ok(Self::Plugin),
            _ => Err(Error::Config(format!("unsupported provider type: {value}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelType {
    OpenAi,
    Anthropic,
    Gemini,
}

impl ModelType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
}

impl FromStr for ModelType {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "openai" => Ok(Self::OpenAi),
            "anthropic" => Ok(Self::Anthropic),
            "gemini" => Ok(Self::Gemini),
            _ => Err(Error::Config(format!("unsupported model type: {value}"))),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ModelConfigInput {
    #[serde(default)]
    pub sort_order: i64,
    pub display_name: String,
    /// 供应商分组的自定义显示名;同一 base_url 主机下的模型共享。
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(rename = "type")]
    pub model_type: ModelType,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub use_full_url: bool,
    #[serde(default)]
    pub api_key: String,
    /// 可选的备用 API 密钥列表。省略表示保留现有值（创建时默认为空），
    /// 显式传入 `[]` 表示清空。
    #[serde(default)]
    pub backup_api_keys: Option<Vec<String>>,
    /// 每把密钥允许的并发上限，0 表示不限。省略表示保留现有值（创建时默认为 0）。
    #[serde(default)]
    pub max_concurrency_per_key: Option<u32>,
    /// 是否允许在用户主动模型测试得到确定性结果后自动停用；默认关闭。
    #[serde(default)]
    pub auto_disable: Option<bool>,
    pub tooltip_data: String,
    pub model_id: String,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub openai_endpoint: String,
    #[serde(default)]
    pub openai_extra_params_enabled: bool,
    #[serde(default = "empty_object")]
    pub openai_extra_params: serde_json::Value,
    #[serde(default)]
    pub custom_headers_enabled: bool,
    #[serde(default = "empty_object")]
    pub custom_headers: serde_json::Value,
    #[serde(default)]
    pub anthropic_extra_params_enabled: bool,
    #[serde(default = "empty_object")]
    pub anthropic_extra_params: serde_json::Value,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub anthropic_max_tokens: Option<u64>,
    #[serde(default)]
    pub anthropic_thinking_effort: Option<String>,
    pub thinking_budget_tokens: Option<u64>,
}

impl ModelConfigInput {
    /// 归一化后的输入所对应的实际供应商种类。
    pub fn provider_type(&self) -> ProviderType {
        provider_type_for(self.model_type, &self.openai_endpoint)
    }

    /// 归一化后的输入实际会被请求的 URL。
    pub fn request_url(&self) -> Result<String> {
        resolve_request_url(
            self.model_type,
            &self.base_url,
            &self.openai_endpoint,
            &self.model_id,
            self.use_full_url,
        )
    }
}

#[derive(Clone, Serialize)]
pub struct ModelConfig {
    pub provider_id: Option<String>,
    pub model_hash: String,
    pub sort_order: i64,
    pub display_name: String,
    pub group_name: Option<String>,
    /// 序列化键名沿用历史接口的 `type`。
    #[serde(rename = "type")]
    pub model_type: ModelType,
    #[serde(serialize_with = "serialize_public_url")]
    pub base_url: String,
    pub use_full_url: bool,
    #[serde(serialize_with = "serialize_hidden_key")]
    pub api_key: String,
    /// 只暴露备用密钥数量，绝不序列化密钥值。
    #[serde(
        rename = "backup_api_key_count",
        serialize_with = "serialize_backup_api_key_count"
    )]
    pub(crate) backup_api_keys: BackupApiKeys,
    pub max_concurrency_per_key: u32,
    /// 模型是否可用。停用后不会出现在 Cursor/BYOK 可选目录，旧 ID 也会被拒绝调用。
    pub enabled: bool,
    /// 是否允许模型测试在确定性失败后自动停用。
    pub auto_disable: bool,
    /// 结构化停用原因（`invalid_api_key` / `model_not_found`），未停用时为 None。
    pub disabled_reason: Option<String>,
    pub disabled_at_ms: Option<i64>,
    pub tooltip_data: String,
    pub model_id: String,
    pub reasoning_effort: Option<String>,
    pub openai_endpoint: String,
    pub openai_extra_params_enabled: bool,
    pub openai_extra_params: serde_json::Value,
    pub custom_headers_enabled: bool,
    #[serde(serialize_with = "serialize_hidden_headers")]
    pub custom_headers: serde_json::Value,
    pub anthropic_extra_params_enabled: bool,
    pub anthropic_extra_params: serde_json::Value,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub anthropic_max_tokens: Option<u64>,
    pub anthropic_thinking_effort: Option<String>,
    pub thinking_budget_tokens: Option<u64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// 备用 API 密钥列表。Debug 只输出数量，避免日志或 panic 信息泄漏密钥值。
#[derive(Clone, Default)]
pub struct BackupApiKeys(Vec<String>);

impl BackupApiKeys {
    pub(crate) fn from_strings(values: Vec<String>) -> Self {
        Self(values)
    }

    pub(crate) fn as_slice(&self) -> &[String] {
        &self.0
    }
}

impl fmt::Debug for BackupApiKeys {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BackupApiKeys")
            .field("count", &self.0.len())
            .finish()
    }
}

/// 备用密钥只输出数量，供前端展示“已配置几把备用密钥”。
fn serialize_backup_api_key_count<S>(
    keys: &BackupApiKeys,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    keys.as_slice().len().serialize(serializer)
}

impl fmt::Debug for ModelConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelConfig")
            .field("model_hash", &self.model_hash)
            .finish_non_exhaustive()
    }
}
impl fmt::Debug for ModelConfigInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelConfigInput")
            .field("type", &self.model_type)
            .finish_non_exhaustive()
    }
}

/// Query, userinfo and nonstandard paths may contain credentials. Never expose them in lists.
pub(crate) fn public_url(value: &str) -> String {
    let Ok(url) = Url::parse(value) else {
        return String::new();
    };
    if url.query().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || value.contains('@')
        || value.contains('\\')
        || value.contains("..")
        || !matches!(
            url.path().trim_end_matches('/'),
            "" | "/v1" | "/v1beta" | "/v1/messages" | "/v1/chat/completions" | "/v1/responses"
        )
    {
        format!("{}/[redacted]", url.origin().ascii_serialization())
    } else {
        value.to_owned()
    }
}
fn serialize_public_url<S: serde::Serializer>(
    value: &str,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(&public_url(value))
}
fn serialize_hidden_key<S: serde::Serializer>(
    _: &str,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str("")
}
pub(crate) fn hidden_headers() -> serde_json::Value {
    serde_json::json!({"__stored__":"[redacted]"})
}
fn serialize_hidden_headers<S: serde::Serializer>(
    value: &serde_json::Value,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    if value == &empty_object() {
        value.serialize(s)
    } else {
        hidden_headers().serialize(s)
    }
}

impl ModelConfig {
    pub fn provider_type(&self) -> ProviderType {
        provider_type_for(self.model_type, &self.openai_endpoint)
    }

    pub fn request_url(&self) -> Result<String> {
        resolve_request_url(
            self.model_type,
            &self.base_url,
            &self.openai_endpoint,
            &self.model_id,
            self.use_full_url,
        )
    }

    pub fn backup_api_keys(&self) -> &[String] {
        self.backup_api_keys.as_slice()
    }

    pub fn max_output_tokens(&self) -> Option<u64> {
        match self.model_type {
            ModelType::OpenAi => self.max_completion_tokens,
            ModelType::Anthropic => self.anthropic_max_tokens.or(self.max_completion_tokens),
            ModelType::Gemini => self.max_completion_tokens,
        }
    }

    pub fn extra_params(&self) -> &serde_json::Value {
        match self.model_type {
            ModelType::OpenAi if self.openai_extra_params_enabled => &self.openai_extra_params,
            ModelType::Anthropic if self.anthropic_extra_params_enabled => {
                &self.anthropic_extra_params
            }
            _ => empty_object_ref(),
        }
    }

    pub fn configure(&self, model: &mut super::ModelSpec) {
        model.display_name = Some(self.display_name.clone());
        // A request-selected context is authoritative.  Use the saved model
        // value only when Cursor did not send a context parameter.
        if model.context_window_tokens.is_none() {
            model.context_window_tokens = self.context_window_tokens;
        }
        if model.reasoning.effort.is_none() {
            model.reasoning.effort = match self.model_type {
                ModelType::OpenAi => self.reasoning_effort.clone(),
                ModelType::Anthropic => self.anthropic_thinking_effort.clone(),
                ModelType::Gemini => self.reasoning_effort.clone(),
            };
        }
        model.reasoning.enabled |= model.reasoning.effort.is_some();
    }
}

fn provider_type_for(model_type: ModelType, openai_endpoint: &str) -> ProviderType {
    match model_type {
        ModelType::Anthropic => ProviderType::Anthropic,
        ModelType::Gemini => ProviderType::Gemini,
        ModelType::OpenAi if openai_endpoint == OPENAI_RESPONSES_ENDPOINT => {
            ProviderType::OpenAiResponses
        }
        ModelType::OpenAi => ProviderType::OpenAiChat,
    }
}

pub fn normalize_model_input(input: &ModelConfigInput) -> Result<ModelConfigInput> {
    let display_name = required(&input.display_name, "model display name")?;
    let group_name = input
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(String::from);
    let base_url = normalize_request_url(&input.base_url)?;
    let api_key = required(&input.api_key, "model API key")?;
    let backup_api_keys = normalize_backup_api_keys(input.backup_api_keys.as_deref(), &api_key)?;
    let max_concurrency_per_key = normalize_max_concurrency_per_key(input.max_concurrency_per_key)?;
    let tooltip_data = required(&input.tooltip_data, "model tooltip")?;
    let model_id = required(&input.model_id, "model id")?;
    let reasoning_effort = normalize_effort(input.reasoning_effort.as_deref(), true)?;
    let anthropic_thinking_effort = match input.model_type {
        ModelType::Anthropic => Some(
            normalize_effort(
                input.anthropic_thinking_effort.as_deref().or(Some("xhigh")),
                false,
            )?
            .expect("Anthropic effort has a default"),
        ),
        ModelType::OpenAi => None,
        ModelType::Gemini => None,
    };
    let openai_endpoint = match input.model_type {
        ModelType::OpenAi => normalize_openai_endpoint(&input.openai_endpoint)?,
        ModelType::Anthropic => String::new(),
        ModelType::Gemini => String::new(),
    };
    validate_object(&input.openai_extra_params, "OpenAI extra params")?;
    validate_object(&input.anthropic_extra_params, "Anthropic extra params")?;
    validate_headers(&input.custom_headers)?;

    let normalized = ModelConfigInput {
        sort_order: input.sort_order.max(0),
        display_name,
        group_name,
        model_type: input.model_type,
        base_url,
        use_full_url: input.use_full_url,
        api_key,
        backup_api_keys,
        max_concurrency_per_key,
        auto_disable: input.auto_disable,
        tooltip_data,
        model_id,
        reasoning_effort: matches!(input.model_type, ModelType::OpenAi | ModelType::Gemini)
            .then_some(reasoning_effort)
            .flatten(),
        openai_endpoint,
        openai_extra_params_enabled: input.model_type == ModelType::OpenAi
            && input.openai_extra_params_enabled,
        openai_extra_params: if input.model_type == ModelType::OpenAi {
            input.openai_extra_params.clone()
        } else {
            empty_object()
        },
        custom_headers_enabled: input.custom_headers_enabled,
        custom_headers: input.custom_headers.clone(),
        anthropic_extra_params_enabled: input.model_type == ModelType::Anthropic
            && input.anthropic_extra_params_enabled,
        anthropic_extra_params: if input.model_type == ModelType::Anthropic {
            input.anthropic_extra_params.clone()
        } else {
            empty_object()
        },
        context_window_tokens: positive(input.context_window_tokens, "context window")?,
        max_completion_tokens: positive(input.max_completion_tokens, "max completion tokens")?,
        anthropic_max_tokens: positive(input.anthropic_max_tokens, "Anthropic max tokens")?,
        anthropic_thinking_effort,
        thinking_budget_tokens: positive(input.thinking_budget_tokens, "thinking budget")?,
    };
    resolve_request_url(
        normalized.model_type,
        &normalized.base_url,
        &normalized.openai_endpoint,
        &normalized.model_id,
        normalized.use_full_url,
    )?;
    Ok(normalized)
}

pub fn model_hash(input: &ModelConfigInput) -> Result<String> {
    let normalized = normalize_model_input(input)?;
    let request_url = resolve_request_url(
        normalized.model_type,
        &normalized.base_url,
        &normalized.openai_endpoint,
        &normalized.model_id,
        normalized.use_full_url,
    )?;
    let mut parts = vec![
        request_url,
        normalized.model_id,
        normalized.api_key,
        normalized.display_name,
    ];
    if normalized.model_type == ModelType::OpenAi {
        parts.push(normalized.openai_endpoint);
    }
    let digest = Sha256::digest(parts.join("\n").as_bytes());
    Ok(hex::encode(&digest[..8]))
}

pub fn normalize_request_url(value: &str) -> Result<String> {
    let value = value.trim();
    let url = Url::parse(value)
        .map_err(|error| Error::Config(format!("invalid model request URL: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::Config(
            "model request URL must be an HTTP(S) URL with a host".into(),
        ));
    }
    if url.fragment().is_some() {
        return Err(Error::Config(
            "model request URL cannot contain a fragment".into(),
        ));
    }
    Ok(value.into())
}

pub fn resolve_request_url(
    model_type: ModelType,
    base_url: &str,
    openai_endpoint: &str,
    model_id: &str,
    use_full_url: bool,
) -> Result<String> {
    let base_url = normalize_request_url(base_url)?;
    if use_full_url {
        return Ok(base_url);
    }
    let endpoint = match model_type {
        ModelType::OpenAi => normalize_openai_endpoint(openai_endpoint)?,
        ModelType::Anthropic => "/v1/messages".into(),
        ModelType::Gemini => return resolve_gemini_request_url(&base_url, model_id),
    };
    append_standard_endpoint(&base_url, &endpoint)
}

/// Gemini 的流式端点把模型名放在路径里，并要求 `alt=sse`。
/// 不能用 `append_standard_endpoint`：`?alt=sse` 会被当成路径编码。
fn resolve_gemini_request_url(base_url: &str, model_id: &str) -> Result<String> {
    let mut url = Url::parse(base_url)
        .map_err(|error| Error::Config(format!("invalid model server URL: {error}")))?;
    let base_path = url.path().trim_end_matches('/');
    let base_path = base_path
        .strip_suffix("/v1beta")
        .or_else(|| base_path.strip_suffix("/v1"))
        .unwrap_or(base_path);
    let model_id = model_id.trim();
    let model_id = model_id.strip_prefix("models/").unwrap_or(model_id);
    if model_id.is_empty() {
        return Err(Error::Config("Gemini model id is required".into()));
    }
    url.set_path(&format!(
        "{base_path}/v1beta/models/{model_id}:streamGenerateContent"
    ));
    url.set_query(Some("alt=sse"));
    normalize_request_url(url.as_str())
}

fn append_standard_endpoint(base_url: &str, endpoint: &str) -> Result<String> {
    let mut url = Url::parse(base_url)
        .map_err(|error| Error::Config(format!("invalid model server URL: {error}")))?;
    let base_path = url.path().trim_end_matches('/').to_string();
    let endpoint = if has_trailing_version(&base_path) {
        endpoint.strip_prefix("/v1").unwrap_or(endpoint)
    } else {
        endpoint
    };
    url.set_path(&format!("{base_path}{endpoint}"));
    normalize_request_url(url.as_str())
}

fn has_trailing_version(path: &str) -> bool {
    let Some(segment) = path.rsplit('/').next() else {
        return false;
    };
    segment.strip_prefix('v').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

pub fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "x-api-key"
            | "api-key"
            | "x-goog-api-key"
            | "cookie"
            | "set-cookie"
    )
}

fn normalize_openai_endpoint(value: &str) -> Result<String> {
    match value.trim() {
        "" | OPENAI_RESPONSES_ENDPOINT => Ok(OPENAI_RESPONSES_ENDPOINT.into()),
        OPENAI_CHAT_ENDPOINT => Ok(OPENAI_CHAT_ENDPOINT.into()),
        value => Err(Error::Config(format!(
            "unsupported OpenAI endpoint: {value}"
        ))),
    }
}

fn normalize_effort(value: Option<&str>, allow_empty: bool) -> Result<Option<String>> {
    let value = value.unwrap_or_default().trim().to_ascii_lowercase();
    if value.is_empty() && allow_empty {
        return Ok(None);
    }
    if matches!(
        value.as_str(),
        "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    ) {
        Ok(Some(value))
    } else {
        Err(Error::Config(format!(
            "unsupported reasoning effort: {value}"
        )))
    }
}

fn positive(value: Option<u64>, label: &str) -> Result<Option<u64>> {
    match value {
        Some(0) => Err(Error::Config(format!("{label} must be greater than zero"))),
        value => Ok(value),
    }
}

fn required(value: &str, label: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        Err(Error::Config(format!("{label} cannot be empty")))
    } else {
        Ok(value.into())
    }
}

fn validate_object(value: &serde_json::Value, label: &str) -> Result<()> {
    if value.is_object() {
        Ok(())
    } else {
        Err(Error::Config(format!("{label} must be a JSON object")))
    }
}

pub(crate) fn validate_headers(value: &serde_json::Value) -> Result<()> {
    validate_object(value, "custom headers")?;
    for (name, value) in value.as_object().expect("validated object") {
        if name.trim().is_empty() || !value.is_string() {
            return Err(Error::Config(
                "custom headers must have non-empty names and string values".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn normalize_backup_api_keys(
    values: Option<&[String]>,
    primary: &str,
) -> Result<Option<Vec<String>>> {
    let Some(values) = values else {
        return Ok(None);
    };
    let mut normalized = Vec::with_capacity(values.len());
    let mut seen = HashSet::with_capacity(values.len());
    for value in values {
        let value = value.trim();
        if value.is_empty() || value == primary || !seen.insert(value) {
            continue;
        }
        if normalized.len() >= MAX_BACKUP_API_KEYS {
            return Err(Error::Config(format!(
                "a model can have at most {MAX_BACKUP_API_KEYS} backup API keys"
            )));
        }
        validate_backup_api_key(value)?;
        normalized.push(value.to_owned());
    }
    Ok(Some(normalized))
}

fn validate_backup_api_key(value: &str) -> Result<()> {
    if value.len() > MAX_BACKUP_API_KEY_BYTES {
        return Err(Error::Config(format!(
            "each backup API key must be at most {MAX_BACKUP_API_KEY_BYTES} bytes"
        )));
    }
    HeaderValue::from_str(value)
        .map(|_| ())
        .map_err(|_| Error::Config("backup API key is not a valid HTTP header value".into()))
}

pub(crate) fn normalize_max_concurrency_per_key(value: Option<u32>) -> Result<Option<u32>> {
    match value {
        Some(value) if value > MAX_CONCURRENCY_PER_KEY => Err(Error::Config(format!(
            "max concurrency per key must be between 0 and {MAX_CONCURRENCY_PER_KEY}"
        ))),
        value => Ok(value),
    }
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

fn empty_object_ref() -> &'static serde_json::Value {
    static EMPTY: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    EMPTY.get_or_init(empty_object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_request_url_appends_stream_endpoint_with_alt_sse() {
        let url = resolve_request_url(
            ModelType::Gemini,
            "https://generativelanguage.googleapis.com",
            "",
            "gemini-3-pro-preview",
            false,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-preview:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn gemini_request_url_preserves_proxy_path_and_normalizes_version() {
        // 编程套餐常把 API 挂在子路径下；只替换末尾的版本段和模型段。
        let url = resolve_request_url(
            ModelType::Gemini,
            "https://proxy.example/api/gemini/v1beta/",
            "",
            "models/gemini-3-flash-preview",
            false,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://proxy.example/api/gemini/v1beta/models/gemini-3-flash-preview:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn gemini_request_url_requires_a_model_id() {
        let error = resolve_request_url(
            ModelType::Gemini,
            "https://generativelanguage.googleapis.com",
            "",
            "   ",
            false,
        )
        .unwrap_err();
        assert!(matches!(error, Error::Config(_)));
    }

    #[test]
    fn gemini_full_request_url_is_used_verbatim() {
        let url = resolve_request_url(
            ModelType::Gemini,
            "https://proxy.example/custom/gemini:streamGenerateContent?alt=sse",
            "",
            "ignored-model",
            true,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://proxy.example/custom/gemini:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn gemini_model_type_round_trips_through_serde_and_display() {
        assert_eq!(ModelType::from_str("gemini").unwrap(), ModelType::Gemini);
        assert_eq!(ModelType::Gemini.as_str(), "gemini");
        let json = serde_json::to_value(ModelType::Gemini).unwrap();
        assert_eq!(json, serde_json::json!("gemini"));
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReasoningSpec {
    pub enabled: bool,
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelLatency {
    #[default]
    Standard,
    Fast,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelSpec {
    pub model_id: String,
    pub display_name: Option<String>,
    pub reasoning: ReasoningSpec,
    pub latency: ModelLatency,
    pub max_output_tokens: Option<u64>,
    pub context_window_tokens: Option<u64>,
    #[serde(default)]
    pub supports_image_generation: bool,
    #[serde(default)]
    pub extra_params: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop_sequences: Vec<String>,
}

impl ModelSpec {
    pub fn new(model_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            display_name: None,
            reasoning: ReasoningSpec::default(),
            latency: ModelLatency::Standard,
            max_output_tokens: None,
            context_window_tokens: None,
            supports_image_generation: false,
            extra_params: serde_json::json!({}),
            temperature: None,
            top_p: None,
            stop_sequences: Vec::new(),
        }
    }
}
