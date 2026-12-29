//! The scan of a job, its approval, and what starts and stops a run.
//! The store holds the rules, and changes all or nothing. A route gives each refusal its words.

use axum::{Json, extract::State, http::StatusCode};
use emaigrator_core::{Access, JobStatus, Plan, Side};
use emaigrator_engine::{Job, MissingSecret, Resolution, StoreError, check_answers};
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, ApiJson, Code, JobId},
    routes::draft::{Shown, access, shown},
    session::SignedIn,
    wire::{ApiErrorBody, ApproveRequest, Migration, PreflightPlan},
};

/// A second call during a scan starts no other.
#[utoipa::path(post, path = "/api/v1/migrations/{id}/preflight", params(("id" = Uuid, Path)), responses(
    (status = 202), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn start_preflight(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Result<StatusCode, ApiError> {
    let access = access(&user);
    if let Err(error) = app.store.start_preflight(access, id).await {
        return Err(refusal(&app, access, id, error).await);
    }
    Ok(StatusCode::ACCEPTED)
}

/// Each pair names the one account of an IMAP destination. When that account is changed after the list was saved, a new
/// password does not help, but the list has to be saved again.
async fn refusal(app: &AppState, access: Access, id: Uuid, error: StoreError) -> ApiError {
    let is_other = |one: &MissingSecret| one.side == Side::To && one.mailbox.is_some();
    if matches!(error, StoreError::NotReady("CONNECTION_NOT_TESTED"))
        && let Ok(missing) = app.store.missing_secrets(access, id).await
        && missing.iter().any(is_other)
    {
        return ApiError {
            message: "The account of the destination has changed since the list of mailboxes was saved. Save the list again \
                      with the new account as the destination of each pair."
                .to_owned(),
            ..ApiError::new(Code::NoMailboxes)
        };
    }
    error.into()
}

/// Empty while a scan runs. 404 without a plan.
#[utoipa::path(get, path = "/api/v1/migrations/{id}/preflight", params(("id" = Uuid, Path)), responses(
    (status = 200, body = PreflightPlan), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
))]
pub(crate) async fn preflight(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Result<Json<PreflightPlan>, ApiError> {
    let job = app.store.job(access(&user), id).await?;
    let scanning = job.status == JobStatus::PreFlight;
    let plan = if scanning {
        Plan::default()
    } else {
        job.plan.ok_or_else(|| ApiError::new(Code::NotFound))?
    };
    Ok(Json(PreflightPlan {
        scanning,
        scan_no: job.preflight_no,
        issues: plan.issues,
        estimate: plan.estimate,
    }))
}

#[utoipa::path(post, path = "/api/v1/migrations/{id}/approve", params(("id" = Uuid, Path)),
    request_body = ApproveRequest, responses(
    (status = 200, body = Migration), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn approve(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    ApiJson(body): ApiJson<ApproveRequest>,
) -> Shown {
    let access = access(&user);
    let answers = body.resolutions.into_iter().map(|answer| Resolution {
        issue_id: answer.issue_id,
        action: answer.action,
        new_name: answer.new_name,
    });
    let answers: Vec<_> = answers.collect();
    let approved = app.store.approve(access, id, body.scan_no, answers.clone());
    match approved.await {
        Ok(_) => shown(&app, access, id).await,
        Err(StoreError::NotReady("UNRESOLVED_ISSUES")) => {
            let job = app.store.job(access, id).await?;
            if job.status != JobStatus::AwaitingApproval {
                return Err(StoreError::InvalidState(job.status).into());
            }
            // Scanned again since the refusal: the ids are about other folders now.
            if job.preflight_no != body.scan_no {
                return Err(ApiError::new(Code::PlanChanged));
            }
            Err(unresolved(&job, &answers))
        }
        Err(error) => Err(error.into()),
    }
}

/// Why the store refused these answers, by issue id.
fn unresolved(job: &Job, answers: &[Resolution]) -> ApiError {
    let checked = job.to.zip(job.plan.as_ref());
    let bad = checked.and_then(|(to, plan)| check_answers(to, plan, answers).err());
    let bad = bad.unwrap_or_default();
    let missing = |id| (id, vec!["Choose what to do with this folder.".to_owned()]);
    let (code, fields) = if bad.wrong.is_empty() {
        let fields = bad.missing.into_iter().map(missing).collect();
        (Code::UnresolvedIssues, fields)
    } else {
        let fields = bad.wrong.into_iter().map(|(id, text)| (id, vec![text]));
        (Code::ValidationFailed, fields.collect())
    };
    ApiError {
        fields,
        ..ApiError::new(code)
    }
}

#[utoipa::path(post, path = "/api/v1/migrations/{id}/pause", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Migration), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn pause(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Shown {
    app.store.pause(access(&user), id).await?;
    shown(&app, access(&user), id).await
}

#[utoipa::path(post, path = "/api/v1/migrations/{id}/resume", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Migration), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn resume(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Shown {
    app.store.resume(access(&user), id).await?;
    shown(&app, access(&user), id).await
}

/// A running job keeps its status until its last mailbox stops.
#[utoipa::path(post, path = "/api/v1/migrations/{id}/cancel", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Migration), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn cancel(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Shown {
    app.store.cancel(access(&user), id).await?;
    shown(&app, access(&user), id).await
}

/// Copies what is new or failed. Needs the secrets once more, because the end of a run deletes them.
#[utoipa::path(post, path = "/api/v1/migrations/{id}/rerun", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Migration), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn rerun(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Shown {
    app.store.rerun(access(&user), id).await?;
    shown(&app, access(&user), id).await
}

/// Compares with the live destination and copies what is missing there.
#[utoipa::path(post, path = "/api/v1/migrations/{id}/reconcile", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Migration), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn reconcile(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Shown {
    let access = access(&user);
    if let Err(error) = app.store.reconcile(access, id).await {
        return Err(refusal(&app, access, id, error).await);
    }
    shown(&app, access, id).await
}
