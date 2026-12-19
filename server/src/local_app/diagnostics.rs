//! In-memory metadata for explicitly enabled diagnostics of locally routed Cursor traffic.

use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::{Request, State},
    http::{header, Method},
    middleware::Next,
    response::Response,
};
use parking_lot::Mutex;
use serde::Serialize;

use crate::api::cursor::proxy::UPSTREAM_URL_HEADER;

const MAX_OBSERVATIONS: usize = 200;

#[derive(Clone, Default)]
pub(crate) struct ProxyDiagnostics(Arc<Mutex<Capture>>);

#[derive(Default)]
struct Capture {
    last_catalog: Option<CatalogDelivery>,
    enabled: bool,
    generation: u64,
    observations: VecDeque<ProxyObservation>,
}

#[derive(Serialize)]
pub(crate) struct ProxySnapshot {
    last_catalog: Option<CatalogDelivery>,
    enabled: bool,
    observations: Vec<ProxyObservation>,
}

#[derive(Clone, Serialize)]
struct ProxyObservation {
    at_ms: u64,
    operation: &'static str,
    method: &'static str,
    format: &'static str,
    status: u16,
    response_headers_ms: u64,
}

// Ephemeral delivery indicator, independent of opt-in detailed observations.
#[derive(Clone, Copy, Serialize)]
struct CatalogDelivery {
    at_ms: i64,
    count: usize,
}

struct Pending {
    generation: u64,
    started: Instant,
    at_ms: u64,
    operation: &'static str,
    method: &'static str,
    format: &'static str,
}

impl ProxyDiagnostics {
    pub(crate) fn snapshot(&self) -> ProxySnapshot {
        let capture = self.0.lock();
        ProxySnapshot {
            last_catalog: capture.last_catalog,
            enabled: capture.enabled,
            observations: capture.observations.iter().rev().cloned().collect(),
        }
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        let mut capture = self.0.lock();
        if capture.enabled != enabled {
            capture.enabled = enabled;
            capture.generation = capture.generation.wrapping_add(1);
            capture.observations.clear();
        }
    }

    fn begin(&self, request: &Request) -> Option<Pending> {
        let capture = self.0.lock();
        if !capture.enabled || !request.headers().contains_key(UPSTREAM_URL_HEADER) {
            return None;
        }
        let operation = operation(request.uri().path())?;
        let method = if request.method() == Method::POST {
            "POST"
        } else if request.method() == Method::GET {
            "GET"
        } else {
            "other"
        };
        let format = match request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
        {
            Some("application/json") => "json",
            Some("application/proto" | "application/x-protobuf") => "protobuf",
            Some("application/connect+proto" | "application/connect+json") => "connect",
            Some(_) => "other",
            None => "unspecified",
        };
        Some(Pending {
            generation: capture.generation,
            started: Instant::now(),
            at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
            operation,
            method,
            format,
        })
    }

    fn complete(&self, pending: Pending, status: u16) {
        let mut capture = self.0.lock();
        if !capture.enabled || capture.generation != pending.generation {
            return;
        }
        if capture.observations.len() == MAX_OBSERVATIONS {
            capture.observations.pop_front();
        }
        capture.observations.push_back(ProxyObservation {
            at_ms: pending.at_ms,
            operation: pending.operation,
            method: pending.method,
            format: pending.format,
            status,
            response_headers_ms: pending
                .started
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
        });
    }
}

pub(crate) async fn observe(
    State(diagnostics): State<ProxyDiagnostics>,
    request: Request,
    next: Next,
) -> Response {
    let via_proxy = request.headers().contains_key(UPSTREAM_URL_HEADER);
    let capture = diagnostics.begin(&request);
    let response = next.run(request).await;
    if via_proxy && response.status().is_success() {
        if let Some(count) = response
            .extensions()
            .get::<crate::cursor::services::model_catalog::CatalogCount>()
        {
            diagnostics.0.lock().last_catalog = Some(CatalogDelivery {
                at_ms: crate::store::now_ms(),
                count: count.0,
            });
        }
    }
    if let Some(capture) = capture {
        diagnostics.complete(capture, response.status().as_u16());
    }
    response
}

fn operation(path: &str) -> Option<&'static str> {
    match path {
        "/agent.v1.AgentService/RunSSE" => Some("RunSSE"),
        "/aiserver.v1.InferenceService/RunInferenceSSE" => Some("RunInferenceSSE"),
        "/aiserver.v1.BidiService/BidiAppend" => Some("BidiAppend"),
        "/aiserver.v1.AiService/AvailableModels" => Some("AvailableModels"),
        "/agent.v1.AgentService/GetUsableModels" | "/aiserver.v1.AiService/GetUsableModels" => {
            Some("GetUsableModels")
        }
        "/aiserver.v1.AiService/GetServerConfig"
        | "/aiserver.v1.ServerConfigService/GetServerConfig" => Some("GetServerConfig"),
        "/aiserver.v1.AiService/WriteGitCommitMessage" => Some("WriteGitCommitMessage"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn request(path: &str) -> Request {
        axum::http::Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(
                UPSTREAM_URL_HEADER,
                "https://api2.cursor.sh/?key=private-query",
            )
            .header(header::AUTHORIZATION, "Bearer private-header")
            .header(
                header::CONTENT_TYPE,
                "application/connect+proto; private-param=1",
            )
            .body(Body::from("private-body"))
            .unwrap()
    }

    #[test]
    fn captures_only_allowlisted_metadata_for_local_proxy_requests() {
        let diagnostics = ProxyDiagnostics::default();
        let request = request("/agent.v1.AgentService/RunSSE?key=private-query");
        assert!(diagnostics.begin(&request).is_none());
        diagnostics.set_enabled(true);
        assert!(diagnostics.begin(&Request::new(Body::empty())).is_none());
        diagnostics.complete(diagnostics.begin(&request).unwrap(), 200);
        let encoded = serde_json::to_string(&diagnostics.snapshot()).unwrap();
        assert!(encoded.contains("RunSSE"));
        assert!(encoded.contains("\"status\":200"));
        assert!(!encoded.contains("private"));
        assert!(!encoded.contains("api2.cursor.sh"));
    }

    #[test]
    fn disabling_discards_in_flight_observations_and_capture_is_bounded() {
        let diagnostics = ProxyDiagnostics::default();
        let request = request("/aiserver.v1.BidiService/BidiAppend");
        diagnostics.set_enabled(true);
        let pending = diagnostics.begin(&request).unwrap();
        diagnostics.set_enabled(false);
        diagnostics.set_enabled(true);
        diagnostics.complete(pending, 200);
        assert!(diagnostics.snapshot().observations.is_empty());
        for _ in 0..=MAX_OBSERVATIONS {
            diagnostics.complete(diagnostics.begin(&request).unwrap(), 204);
        }
        assert_eq!(diagnostics.snapshot().observations.len(), MAX_OBSERVATIONS);
    }
}
