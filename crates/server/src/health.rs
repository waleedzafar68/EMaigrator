//! What a container, a load balancer and `emaigrator health` ask.

use std::time::Duration;

use axum::{Json, extract::State, http::StatusCode};
use tokio::time::timeout;

use crate::{
    AppState,
    error::{ApiError, Code},
    wire::{ApiErrorBody, Health},
};

/// The pool alone waits 30 s for a database that is away.
const LIMIT: Duration = Duration::from_secs(2);

const OK: Json<Health> = Json(Health { status: "ok" });

/// The process answers.
#[utoipa::path(get, path = "/health/live", responses((status = 200, body = Health)))]
pub async fn live() -> Json<Health> {
    OK
}

/// Database, schema and key are fine.
#[utoipa::path(get, path = "/health", responses((status = 200, body = Health), (status = 503, body = ApiErrorBody)))]
pub async fn health(State(app): State<AppState>) -> Result<Json<Health>, (StatusCode, ApiError)> {
    let ready = timeout(LIMIT, app.store.ready()).await;
    let error = match ready {
        Ok(Ok(())) => return Ok(OK),
        Ok(Err(error)) => error.into(),
        Err(_) => {
            tracing::error!("the database gave no answer within {LIMIT:?}");
            ApiError::new(Code::Internal)
        }
    };
    Err((StatusCode::SERVICE_UNAVAILABLE, error))
}
