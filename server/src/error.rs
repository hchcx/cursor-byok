//! Defines the server-wide error type and error conversions.
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// 供应商在 HTTP 非成功响应中返回的结构化错误。
///
/// 只有能确认响应体符合官方错误对象结构时才会构造此类型；普通文本 404、SSE
/// 错误、超时和 5xx 仍使用 `Error::Provider`，避免自动停用依赖错误文案猜测。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRejection {
    pub status: u16,
    pub error_type: Option<String>,
    pub error_code: Option<String>,
    pub message: String,
}

impl std::fmt::Display for ProviderRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl ProviderRejection {
    /// 返回可以确定自动停用的结构化原因。
    ///
    /// - 400/401/403 必须有明确的 API key 错误码；通用错误不会停用模型。
    /// - 404 只在带有模型级错误码时停用；Anthropic 的通用 `not_found_error`
    ///   无法区分路由 404 和模型不存在，因此不参与自动停用。
    pub fn auto_disable_reason(&self) -> Option<&'static str> {
        let kind = self
            .error_type
            .as_deref()
            .map(str::to_ascii_lowercase);
        let code = self.error_code.as_deref().map(str::to_ascii_lowercase);
        let kind = kind.as_deref();
        let code = code.as_deref();
        match self.status {
            400 | 401 | 403
                if matches!(
                    code,
                    Some("invalid_api_key" | "api_key_invalid" | "apikey_invalid")
                ) =>
            {
                Some("invalid_api_key")
            }
            401 | 403
                if matches!(kind, Some("authentication_error" | "invalid_api_key"))
                    || matches!(code, Some("invalid_api_key")) =>
            {
                Some("invalid_api_key")
            }
            404 if matches!(
                code,
                Some("model_not_found" | "model_not_found_error" | "invalid_model")
            ) || matches!(kind, Some("model_not_found" | "invalid_model")) =>
            {
                Some("model_not_found")
            }
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("provider error: {message}")]
    ProviderRateLimited {
        message: String,
        retry_after: Option<std::time::Duration>,
    },
    #[error("provider error: {0}")]
    ProviderRejected(ProviderRejection),
    #[error("store error: {0}")]
    Store(String),
    #[error("run was cancelled")]
    Cancelled,
    #[error("run not found: {0}")]
    RunNotFound(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("database migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error(
        "database migration stage '{stage}' timed out after {timeout_seconds} seconds; close other Cursor BYOK processes and try again"
    )]
    MigrationTimeout { stage: String, timeout_seconds: u64 },
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("protobuf decode error: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("protobuf encode error: {0}")]
    Encode(#[from] prost::EncodeError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Config(_) | Self::Protocol(_) | Self::Decode(_) | Self::Json(_) => {
                StatusCode::BAD_REQUEST
            }
            Self::RunNotFound(_) => StatusCode::NOT_FOUND,
            Self::Provider(_) | Self::ProviderRateLimited { .. } | Self::ProviderRejected(_)
            | Self::Http(_) => StatusCode::BAD_GATEWAY,
            Self::Cancelled => StatusCode::CONFLICT,
            Self::Store(_)
            | Self::Database(_)
            | Self::Migration(_)
            | Self::MigrationTimeout { .. }
            | Self::Encode(_)
            | Self::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        // 所有回给 UI 的错误统一落日志,否则失败原因只出现在前端提示里。
        tracing::warn!(%status, error = %self, "request failed");
        let code = match status {
            StatusCode::BAD_REQUEST => "invalid_argument",
            StatusCode::NOT_FOUND => "not_found",
            StatusCode::CONFLICT => "aborted",
            StatusCode::BAD_GATEWAY => "unavailable",
            _ => "internal",
        };
        (
            status,
            Json(serde_json::json!({ "code": code, "message": self.to_string() })),
        )
            .into_response()
    }
}
