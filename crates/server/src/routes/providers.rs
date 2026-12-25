//! What can be moved from where to where.

use axum::Json;
use emaigrator_connectors::providers;

use crate::{
    session::SignedIn,
    wire::{ApiErrorBody, ProviderCapability},
};

#[utoipa::path(get, path = "/api/v1/providers", responses(
    (status = 200, body = [ProviderCapability]), (status = 401, body = ApiErrorBody),
))]
pub(crate) async fn list_providers(_: SignedIn) -> Json<Vec<ProviderCapability>> {
    Json(providers().iter().map(Into::into).collect())
}
