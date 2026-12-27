//! What a job has done: the numbers of its last run, and the message log.

use axum::{
    Json,
    extract::{Query, State},
};
use emaigrator_connectors::FieldErrors;
use emaigrator_core::Access;
use emaigrator_engine::{AuditFilter, Job, Mailbox, Page, StoreError};
use serde::Deserialize;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, JobId},
    routes::draft::{access, page_limit, wrong_fields},
    session::SignedIn,
    wire::{ApiErrorBody, AuditEntry, Failures, PageOf, Results, explained},
};

pub(crate) struct RunResult {
    pub job: Job,
    #[expect(dead_code, reason = "for the report of 06.4")]
    pub mailboxes: Vec<Mailbox>,
    pub results: emaigrator_engine::Results,
    /// `None` until every mailbox has begun and ended.
    pub duration: Option<Duration>,
    /// When the retention deletes the records of this job.
    pub records_go_at: Option<OffsetDateTime>,
}

/// The only place that reads the results, so that no two views of them differ.
pub(crate) async fn load(
    state: &AppState,
    access: Access,
    id: Uuid,
) -> Result<RunResult, StoreError> {
    let (job, mailboxes, results) = state.store.results(access, id).await?;
    let times = mailboxes
        .iter()
        .map(|row| row.started_at.zip(row.finished_at));
    let times: Vec<_> = times.collect::<Option<_>>().unwrap_or_default();
    let first = times.iter().map(|(start, _)| *start).min();
    let last = times.iter().map(|(_, end)| *end).max();
    let kept = Duration::days(state.settings.retention.ledger_days.into());
    let ended = job.finished_at.filter(|_| job.data_deleted_at.is_none());
    Ok(RunResult {
        duration: last.zip(first).map(|(last, first)| last - first),
        records_go_at: ended.and_then(|at| at.checked_add(kept)),
        job,
        mailboxes,
        results,
    })
}

#[utoipa::path(get, path = "/api/v1/migrations/{id}/results", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Results), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
))]
pub(crate) async fn results(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Result<Json<Results>, ApiError> {
    let run = load(&app, access(&user), id).await?;
    let failures = run.results.failures.iter().map(|(code, count)| Failures {
        error: explained(code),
        count: *count,
    });
    Ok(Json(Results {
        status: run.job.status,
        counts: run.results.counts.into(),
        matched: run.results.matched,
        checked_at: run.results.checked_at,
        failures: failures.collect(),
        folders: run.results.folders.into_iter().map(Into::into).collect(),
        duration_seconds: run.duration.map(Duration::whole_seconds),
        log_deletes_at: run.records_go_at,
    }))
}

/// As text, so that a wrong one has a name.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AuditQuery {
    q: Option<String>,
    failures_only: Option<String>,
    mailbox_id: Option<String>,
    after: Option<String>,
    limit: Option<String>,
}

/// The message log, oldest first. `q` looks into the subject, the message id and the names of both folders, written `A/B`.
/// While a run goes on, a row can appear behind a page that was read already. After the run nothing is missing.
#[utoipa::path(get, path = "/api/v1/migrations/{id}/audit", params(
    ("id" = Uuid, Path), ("q" = Option<String>, Query), ("failuresOnly" = Option<bool>, Query),
    ("mailboxId" = Option<Uuid>, Query), ("after" = Option<String>, Query),
    ("limit" = Option<u16>, Query, minimum = 1, maximum = 500, description = "100 when it is left out"),
), responses(
    (status = 200, body = PageOf<AuditEntry>), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody),
))]
pub(crate) async fn audit(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    Query(query): Query<AuditQuery>,
) -> Result<Json<PageOf<AuditEntry>>, ApiError> {
    let mut fields = FieldErrors::new();
    let mut wrong = |name: &str, text: &str| {
        fields.insert(name.to_owned(), vec![text.to_owned()]);
    };
    let search = query.q.as_deref().map(str::trim);
    // Mail programs copy a message id with its brackets, and the log holds it without.
    let bare = |text| str::strip_prefix(text, '<').and_then(|text| text.strip_suffix('>'));
    let search = search.map(|text| bare(text).unwrap_or(text));
    let search = search.filter(|text| !text.is_empty()).map(str::to_owned);
    if search.as_deref().is_some_and(|text| text.contains('\0')) {
        wrong("q", "No message holds a NUL character.");
    }
    let failures_only = query.failures_only.map(|text| text.parse()).transpose();
    if failures_only.is_err() {
        wrong("failuresOnly", "Use true or false.");
    }
    let mailbox = query.mailbox_id.map(|text| text.parse()).transpose();
    if mailbox.is_err() {
        wrong("mailboxId", "Use the id of a mailbox.");
    }
    let after = query.after.as_deref();
    if after.is_some_and(|id| id.parse::<i64>().is_err()) {
        wrong("after", "Use the nextAfter of the page before.");
    }
    let limit = page_limit(query.limit.as_deref(), &mut wrong);
    let (Ok(failures_only), Ok(mailbox), true) = (failures_only, mailbox, fields.is_empty()) else {
        return Err(wrong_fields(fields));
    };
    let filter = AuditFilter {
        search,
        failures_only: failures_only.unwrap_or_default(),
        mailbox,
    };
    let page = Page {
        after: query.after,
        limit: Some(limit),
    };
    let rows = app.store.audit(access(&user), id, filter, page).await?;
    let full = rows.len() == usize::from(limit);
    let last = rows.last().filter(|_| full).map(|row| row.id.to_string());
    Ok(Json(PageOf {
        items: rows.into_iter().map(Into::into).collect(),
        next_after: last,
    }))
}
