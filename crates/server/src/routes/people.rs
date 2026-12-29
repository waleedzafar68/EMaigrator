//! Who has an account, and who of them is an admin. For admins, and only within their tenant.

use axum::{Json, extract::State, http::StatusCode};

use crate::{
    AppState,
    error::{ApiError, ApiJson, JobId},
    session::Admin,
    wire::{self, ApiErrorBody, People, SetAdminRequest},
};

impl From<emaigrator_engine::Person> for wire::Person {
    fn from(person: emaigrator_engine::Person) -> Self {
        Self {
            id: person.id,
            email: person.email,
            is_admin: person.is_admin,
            created_at: person.created_at,
        }
    }
}

#[utoipa::path(get, path = "/api/v1/people", responses(
    (status = 200, body = People), (status = 401, body = ApiErrorBody), (status = 403, body = ApiErrorBody),
))]
pub(crate) async fn people(
    Admin(user): Admin,
    State(app): State<AppState>,
) -> Result<Json<People>, ApiError> {
    let people = app.store.people(&user).await?;
    let people = people.into_iter().map(Into::into).collect();
    Ok(Json(People { people }))
}

/// Nobody changes their own right.
#[utoipa::path(patch, path = "/api/v1/people/{id}", params(("id" = Uuid, Path)), request_body = SetAdminRequest, responses(
    (status = 200, body = wire::Person), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 403, body = ApiErrorBody), (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn set_admin(
    Admin(user): Admin,
    State(app): State<AppState>,
    JobId(id): JobId,
    ApiJson(body): ApiJson<SetAdminRequest>,
) -> Result<Json<wire::Person>, ApiError> {
    let person = app.store.set_admin(&user, id, body.is_admin).await?;
    Ok(Json(person.into()))
}

/// Ends every session, reset link and invite of the person. Their migrations go on. Nobody removes themself.
#[utoipa::path(delete, path = "/api/v1/people/{id}", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ApiErrorBody), (status = 403, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn remove(
    Admin(user): Admin,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Result<StatusCode, ApiError> {
    app.store.remove_person(&user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
