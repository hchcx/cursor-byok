//! Shared connection endpoints. Tests perform model discovery, never a paid inference.
use super::ControlService;
use crate::{
    model::ModelType,
    store::{ProviderConnection, ProviderInput},
    Error, Result,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;

pub(super) fn router() -> Router<ControlService> {
    Router::new()
        .route("/__byok-api__/api/providers", get(list).post(create))
        .route(
            "/__byok-api__/api/providers/{id}",
            put(update).delete(remove),
        )
        .route("/__byok-api__/api/providers/{id}/test", post(test))
}
async fn list(State(service): State<ControlService>) -> Result<Json<Vec<ProviderConnection>>> {
    Ok(Json(service.store.provider_connections().await?))
}
async fn create(
    State(service): State<ControlService>,
    Json(input): Json<ProviderInput>,
) -> Result<Json<ProviderConnection>> {
    Ok(Json(
        service.store.save_provider_connection(None, input).await?,
    ))
}
async fn update(
    State(service): State<ControlService>,
    Path(id): Path<String>,
    Json(input): Json<ProviderInput>,
) -> Result<Json<ProviderConnection>> {
    Ok(Json(
        service
            .store
            .save_provider_connection(Some(&id), input)
            .await?,
    ))
}
async fn remove(
    State(service): State<ControlService>,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    service.store.delete_provider_connection(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Deserialize)]
struct TestInput {
    #[serde(rename = "type")]
    model_type: ModelType,
}
async fn test(
    State(service): State<ControlService>,
    Path(id): Path<String>,
    Json(input): Json<TestInput>,
) -> Result<Json<usize>> {
    let connection = service.store.provider_discovery(&id, input.model_type)?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        service.discover_models(&connection),
    )
    .await
    .map_err(|_| Error::Config("provider discovery timed out".into()))?
    .map_err(|_| Error::Config("provider model discovery failed".into()))?;
    Ok(Json(result.models.len()))
}
