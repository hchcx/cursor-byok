//! Sends one Provider HTTP attempt without applying retry policy.

use std::time::{Duration, SystemTime};

use tokio_util::sync::CancellationToken;

use crate::{error::ProviderRejection, Error, Result};

use super::CallRecorder;

#[derive(Debug)]
pub(crate) enum Attempt {
    Response(reqwest::Response),
    Cancelled,
}

pub(crate) async fn send_once<F>(
    label: &str,
    build: F,
    cancellation: &CancellationToken,
    recorder: Option<&CallRecorder>,
) -> Result<Attempt>
where
    F: FnOnce() -> reqwest::RequestBuilder,
{
    let response = tokio::select! {
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        response = build().send() => response.map_err(reqwest::Error::without_url),
    }?;
    if let Some(recorder) = recorder {
        recorder
            .response_headers(response.status().as_u16())
            .await?;
    }
    if response.status().is_success() {
        return Ok(Attempt::Response(response));
    }
    let status = response.status();
    let rate_limited = status == reqwest::StatusCode::TOO_MANY_REQUESTS;
    // Capture the standard Retry-After header before the body consumes the response.
    let retry_after = if rate_limited {
        retry_after(response.headers())
    } else {
        None
    };
    let bytes = tokio::select! {
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        bytes = response.bytes() => bytes,
    };
    if rate_limited {
        // A failed 429 body read must still surface the status and the wait header.
        let message = match &bytes {
            Ok(bytes) => format!("{label} {status}: {}", String::from_utf8_lossy(bytes)),
            Err(_) => format!("{label} {status}"),
        };
        return Err(Error::ProviderRateLimited {
            message,
            retry_after,
        });
    }
    let bytes = bytes.map_err(reqwest::Error::without_url)?;
    let message = format!("{label} {status}: {}", String::from_utf8_lossy(&bytes));
    // 只有 401/403/404 且响应体是官方错误对象时才保留结构化分类；
    // 其余状态或纯文本错误继续使用普通供应商错误，绝不根据文案推断。
    if let Some(rejection) = structured_rejection(status, &bytes, message.clone()) {
        return Err(Error::ProviderRejected(rejection));
    }
    Err(Error::Provider(message))
}

fn structured_rejection(
    status: reqwest::StatusCode,
    bytes: &[u8],
    message: String,
) -> Option<ProviderRejection> {
    if !matches!(status.as_u16(), 400 | 401 | 403 | 404) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let error = value.get("error")?.as_object()?;
    let error_type = error
        .get("type")
        .and_then(serde_json::Value::as_str)
        .or_else(|| error.get("status").and_then(serde_json::Value::as_str))
        .map(str::to_owned);
    let error_code = error
        .get("code")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            value
                .pointer("/error/details/error_code")
                .and_then(serde_json::Value::as_str)
        })
        .map(str::to_owned)
        .or_else(|| {
            error
                .get("details")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .find_map(|detail| detail.get("reason").and_then(serde_json::Value::as_str))
                .map(str::to_owned)
        });
    if error_type.is_none() && error_code.is_none() {
        return None;
    }
    Some(ProviderRejection {
        status: status.as_u16(),
        error_type,
        error_code,
        message,
    })
}

pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value, SystemTime::now())
}

/// Parses a standard Retry-After value: delay-seconds or an HTTP-date.
///
/// Missing or malformed values yield `None`. Delay-seconds saturate on overflow so a
/// huge but syntactically valid wait never collapses into a shorter retry. HTTP-dates
/// in the past clamp to zero.
fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(delay_seconds(value));
    }
    let deadline = httpdate::parse_http_date(value).ok()?;
    Some(deadline.duration_since(now).unwrap_or(Duration::ZERO))
}

fn delay_seconds(value: &str) -> Duration {
    let seconds = value.bytes().fold(0_u64, |total, byte| {
        total
            .saturating_mul(10)
            .saturating_add(u64::from(byte - b'0'))
    });
    Duration::from_secs(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn server(response: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await;
            socket.write_all(response).await.unwrap();
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn non_success_status_is_one_failed_attempt() {
        let url =
            server(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\ndown").await;
        let client = reqwest::Client::new();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::Provider(message) if message.contains("503") && message.contains("down"))
        );
    }

    #[tokio::test]
    async fn response_body_transport_failure_is_one_failed_attempt() {
        let url =
            server(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\n\r\nshort").await;
        let client = reqwest::Client::new();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Http(_)));
    }

    #[tokio::test]
    async fn request_transport_failure_is_one_failed_attempt() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let url = format!("http://{address}");
        let client = reqwest::Client::new();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Http(_)));
    }

    #[test]
    fn provider_rate_limited_displays_like_provider_error() {
        let rate_limited = Error::ProviderRateLimited {
            message: "boom".into(),
            retry_after: Some(Duration::from_secs(5)),
        };
        assert_eq!(
            rate_limited.to_string(),
            Error::Provider("boom".into()).to_string()
        );
    }

    #[test]
    fn retry_after_accepts_delay_seconds() {
        let now = fixed_now();
        assert_eq!(
            parse_retry_after("120", now),
            Some(Duration::from_secs(120))
        );
        assert_eq!(parse_retry_after(" 5 ", now), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after("0", now), Some(Duration::ZERO));
    }

    #[test]
    fn retry_after_saturates_huge_delay_seconds() {
        let now = fixed_now();
        assert_eq!(
            parse_retry_after("999999999999999999999999999", now),
            Some(Duration::from_secs(u64::MAX))
        );
    }

    #[test]
    fn retry_after_accepts_http_date() {
        let now = fixed_now();
        let value = httpdate::fmt_http_date(now + Duration::from_secs(90));
        assert_eq!(
            parse_retry_after(&value, now),
            Some(Duration::from_secs(90))
        );
    }

    #[test]
    fn retry_after_past_http_date_is_zero() {
        let now = fixed_now();
        let value = httpdate::fmt_http_date(now - Duration::from_secs(90));
        assert_eq!(parse_retry_after(&value, now), Some(Duration::ZERO));
    }

    #[test]
    fn retry_after_missing_or_invalid_is_none() {
        let now = fixed_now();
        assert_eq!(parse_retry_after("", now), None);
        assert_eq!(parse_retry_after("   ", now), None);
        assert_eq!(parse_retry_after("-5", now), None);
        assert_eq!(parse_retry_after("not-a-date", now), None);
    }

    #[tokio::test]
    async fn too_many_requests_carries_retry_after() {
        let url = server(
            b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 120\r\nContent-Length: 4\r\n\r\nbusy",
        )
        .await;
        let client = reqwest::Client::new();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        match error {
            Error::ProviderRateLimited {
                message,
                retry_after,
            } => {
                assert_eq!(retry_after, Some(Duration::from_secs(120)));
                assert!(message.contains("429"));
                assert!(message.contains("busy"));
                assert!(!message.contains(&url));
            }
            other => panic!("expected provider rate limited error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn too_many_requests_without_retry_after_is_none() {
        let url = server(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 4\r\n\r\nslow").await;
        let client = reqwest::Client::new();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        match error {
            Error::ProviderRateLimited { retry_after, .. } => assert_eq!(retry_after, None),
            other => panic!("expected provider rate limited error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn too_many_requests_body_transport_failure_keeps_status_and_retry_after() {
        let url = server(
            b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Length: 100\r\n\r\nshort",
        )
        .await;
        let client = reqwest::Client::new();
        let error = send_once("test", || client.get(&url), &CancellationToken::new(), None)
            .await
            .unwrap_err();
        match error {
            Error::ProviderRateLimited {
                message,
                retry_after,
            } => {
                assert_eq!(retry_after, Some(Duration::from_secs(30)));
                assert!(message.contains("429"));
            }
            other => panic!("expected provider rate limited error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn gemini_api_key_error_is_a_provider_rejection() {
        let url = server(
            b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n{\"error\":{\"code\":400,\"message\":\"API key not valid\",\"status\":\"INVALID_ARGUMENT\",\"details\":[{\"reason\":\"API_KEY_INVALID\"}]}}",
        )
        .await;
        let client = reqwest::Client::new();
        let error = send_once(
            "Gemini",
            || client.get(&url),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
        let Error::ProviderRejected(rejection) = error else {
            panic!("expected a structured provider rejection");
        };
        assert_eq!(rejection.status, 400);
        assert_eq!(rejection.error_code.as_deref(), Some("API_KEY_INVALID"));
        assert_eq!(rejection.auto_disable_reason(), Some("invalid_api_key"));
    }

    #[tokio::test]
    async fn gemini_model_not_found_reason_is_a_provider_rejection() {
        let url = server(
            b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n{\"error\":{\"code\":404,\"message\":\"Model not found\",\"status\":\"NOT_FOUND\",\"details\":[{\"reason\":\"MODEL_NOT_FOUND\"}]}}",
        )
        .await;
        let client = reqwest::Client::new();
        let error = send_once(
            "Gemini",
            || client.get(&url),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
        let Error::ProviderRejected(rejection) = error else {
            panic!("expected a structured provider rejection");
        };
        assert_eq!(rejection.error_code.as_deref(), Some("MODEL_NOT_FOUND"));
        assert_eq!(rejection.auto_disable_reason(), Some("model_not_found"));
    }

    #[tokio::test]
    async fn structured_auth_error_is_a_provider_rejection() {
        let url = server(
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 95\r\n\r\n{\"error\":{\"message\":\"Invalid API key\",\"type\":\"invalid_request_error\",\"code\":\"invalid_api_key\"}}",
        )
        .await;
        let client = reqwest::Client::new();
        let error = send_once(
            "OpenAI Chat",
            || client.get(&url),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
        let Error::ProviderRejected(rejection) = error else {
            panic!("expected a structured provider rejection");
        };
        assert_eq!(rejection.status, 401);
        assert_eq!(
            rejection.error_type.as_deref(),
            Some("invalid_request_error")
        );
        assert_eq!(rejection.error_code.as_deref(), Some("invalid_api_key"));
        assert_eq!(rejection.auto_disable_reason(), Some("invalid_api_key"));
    }

    #[tokio::test]
    async fn unstructured_404_stays_a_generic_provider_error() {
        let url =
            server(b"HTTP/1.1 404 Not Found\r\nContent-Length: 17\r\n\r\nroute not found!!").await;
        let client = reqwest::Client::new();
        let error = send_once(
            "OpenAI Chat",
            || client.get(&url),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, Error::Provider(message) if message.contains("404")));
    }

    #[tokio::test]
    async fn structured_model_not_found_reports_a_model_reason() {
        let url = server(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 93\r\n\r\n{\"error\":{\"message\":\"model missing\",\"type\":\"invalid_request_error\",\"code\":\"model_not_found\"}}",
        )
        .await;
        let client = reqwest::Client::new();
        let error = send_once(
            "OpenAI Chat",
            || client.get(&url),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
        let Error::ProviderRejected(rejection) = error else {
            panic!("expected a structured provider rejection");
        };
        assert_eq!(rejection.status, 404);
        assert_eq!(rejection.auto_disable_reason(), Some("model_not_found"));
    }

    fn fixed_now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }
}
