//! Implements provider call inspection and opt-in, redacted diagnostics endpoints.
use axum::{
    extract::{Path, Query, State},
    Extension, Json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    local_app::diagnostics::{ProxyDiagnostics, ProxySnapshot},
    Error, Result,
};

use super::{CallDetail, CallSummary, ControlService};

#[derive(Deserialize)]
pub struct CallQuery {
    #[serde(default = "default_limit")]
    limit: i64,
}

pub async fn list(
    State(service): State<ControlService>,
    Query(query): Query<CallQuery>,
) -> Result<Json<Vec<CallSummary>>> {
    Ok(Json(service.calls(query.limit).await?))
}

pub async fn detail(
    State(service): State<ControlService>,
    Path(call_id): Path<String>,
) -> Result<Json<CallDetail>> {
    Ok(Json(service.call(&call_id).await?))
}

#[derive(Deserialize)]
pub(super) struct CompareQuery {
    left: String,
    right: String,
}

#[derive(Serialize)]
pub(super) struct RequestComparison {
    left: Option<RequestShape>,
    right: Option<RequestShape>,
}

#[derive(Serialize)]
struct RequestShape {
    fields: Vec<&'static str>,
    input_count: Option<usize>,
    tool_count: Option<usize>,
    streaming: Option<bool>,
}

pub(super) async fn compare(
    State(service): State<ControlService>,
    Query(query): Query<CompareQuery>,
) -> Result<Json<RequestComparison>> {
    if query.left == query.right
        || [&query.left, &query.right]
            .iter()
            .any(|id| id.is_empty() || id.len() > 1024)
    {
        return Err(Error::Config(
            "select two different recorded requests".into(),
        ));
    }
    let (left, right) = tokio::try_join!(
        service.recorded_request_body(&query.left),
        service.recorded_request_body(&query.right),
    )?;
    Ok(Json(RequestComparison {
        left: left.as_ref().and_then(request_shape),
        right: right.as_ref().and_then(request_shape),
    }))
}

fn request_shape(body: &Value) -> Option<RequestShape> {
    // Only names from this allowlist and structural counts may leave this endpoint.
    const FIELDS: &[&str] = &[
        "model",
        "messages",
        "input",
        "contents",
        "system",
        "systemInstruction",
        "instructions",
        "tools",
        "tool_choice",
        "toolConfig",
        "reasoning",
        "reasoning_effort",
        "thinking",
        "max_tokens",
        "max_output_tokens",
        "generationConfig",
        "stream",
    ];
    let object = body.as_object()?;
    let count = |value: &Value| {
        if let Some(items) = value.as_array() {
            Some(items.len())
        } else {
            value
                .as_str()
                .map(|text| if text.is_empty() { 0 } else { 1 })
        }
    };
    Some(RequestShape {
        fields: FIELDS
            .iter()
            .copied()
            .filter(|field| object.contains_key(*field))
            .collect(),
        input_count: ["messages", "input", "contents"]
            .into_iter()
            .find_map(|field| object.get(field).and_then(count)),
        tool_count: object.get("tools").and_then(Value::as_array).map(Vec::len),
        streaming: object.get("stream").and_then(Value::as_bool),
    })
}

#[derive(Deserialize)]
pub(super) struct CaptureSetting {
    enabled: bool,
}

pub(super) async fn proxy_diagnostics(
    Extension(diagnostics): Extension<ProxyDiagnostics>,
) -> Json<ProxySnapshot> {
    Json(diagnostics.snapshot())
}

pub(super) async fn set_proxy_diagnostics(
    Extension(diagnostics): Extension<ProxyDiagnostics>,
    Json(setting): Json<CaptureSetting>,
) -> Json<ProxySnapshot> {
    diagnostics.set_enabled(setting.enabled);
    Json(diagnostics.snapshot())
}

fn default_limit() -> i64 {
    100
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_exposes_shape_of_a_recorded_request() {
        let body = json!({
            "model": "private-model-name",
            "messages": [{"content": "private-prompt"}],
            "tools": [{"name": "private-tool"}],
            "private-field": "private-secret",
            "stream": true
        });
        let shape = serde_json::to_value(request_shape(&body).unwrap()).unwrap();
        assert_eq!(
            shape["fields"],
            json!(["model", "messages", "tools", "stream"])
        );
        assert_eq!(shape["input_count"], 1);
        assert_eq!(shape["tool_count"], 1);
        assert_eq!(shape["streaming"], true);
        assert!(!shape.to_string().contains("private"));
        assert!(request_shape(&json!("unstructured body")).is_none());
    }
}
