//! What a job has done: the numbers of its last run, and the message log.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Query, State},
    http::header::{CONTENT_DISPOSITION, CONTENT_TYPE},
    response::IntoResponse,
};
use emaigrator_connectors::{ConnectionSpec, FieldErrors};
use emaigrator_core::{Access, FolderPath, JobStatus, MailboxStatus};
use emaigrator_engine::{AuditFilter, FolderResult, Job, Mailbox, Page, StoreError};
use serde::Deserialize;
use time::{Duration, OffsetDateTime, UtcOffset};
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    task::spawn_blocking,
    time::timeout,
};
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, Code, JobId},
    report::{csv::verification_csv, grouped, pdf::verification_pdf},
    routes::draft::{access, page_limit, wrong_fields},
    session::SignedIn,
    wire::{ApiErrorBody, AuditEntry, Failures, PageOf, Results, explained},
};

pub(crate) struct RunResult {
    pub job: Job,
    pub mailboxes: Vec<Mailbox>,
    pub results: emaigrator_engine::Results,
    /// `None` until every mailbox has begun and ended.
    pub duration: Option<Duration>,
    /// When the retention deletes the records of this job.
    pub records_go_at: Option<OffsetDateTime>,
}

/// Begins the sentence that no short form of the verdict leaves out.
pub(crate) const KEEP: &str = "Keep the old";

impl RunResult {
    /// The folders that nobody could read at the source. In a batch with the address of the mailbox.
    pub fn refused(&self, name: impl Fn(&FolderPath) -> String) -> Vec<String> {
        let of = self.mailboxes.iter().map(|row| (row.id, &row.source));
        let of: HashMap<_, _> = of.collect();
        let refused = self
            .results
            .folders
            .iter()
            .filter(|row| row.error.is_some());
        let named = refused.map(|row| match of.get(&row.mailbox) {
            Some(address) if self.is_batch() => {
                let address = name(&FolderPath(vec![address.as_str().to_owned()]));
                format!("{} ({address})", name(&row.source))
            }
            _ => name(&row.source),
        });
        named.collect()
    }

    fn is_batch(&self) -> bool {
        self.mailboxes.len() > 1
    }

    fn answer(&self, refused: &[String]) -> String {
        let is_batch = self.is_batch();
        let results = &self.results;
        match (results.matched, refused) {
            (Some(true), _) => {
                "Every message that this migration covers is at the destination.".to_owned()
            }
            (Some(false), _) if is_batch => "Not every mailbox matches yet.".to_owned(),
            (Some(false), _) => "The two mailboxes do not match yet.".to_owned(),
            (None, [one]) => {
                format!("Not complete: the folder {one} could not be read at the source.")
            }
            (None, [_, ..]) => {
                let named = &refused[..refused.len().min(3)];
                let more = match refused.len() - named.len() {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                let named = named.join(", ");
                format!(
                    "Not complete: these folders could not be read at the source: {named}{more}."
                )
            }
            (None, []) if results.folders.is_empty() && self.job.status == JobStatus::Completed => {
                "No folder was in the scope of this migration.".to_owned()
            }
            (None, []) => "Not checked: not every folder was compared.".to_owned(),
        }
    }

    /// Whether both mailboxes match, in sentences that somebody can sign. The first one is the answer. `name` writes a
    /// folder.
    pub fn verdict(&self, name: impl Fn(&FolderPath) -> String) -> Vec<String> {
        let Self {
            job,
            mailboxes,
            results,
            ..
        } = self;
        let is_batch = self.is_batch();
        let refused = self.refused(name);
        let mut said = vec![self.answer(&refused)];
        let is_safe = results.matched == Some(true);
        if !is_safe {
            match results.counts.failed {
                0 => {}
                1 => said.push("1 message could not be copied.".to_owned()),
                more => said.push(format!(
                    "{} messages could not be copied.",
                    grouped(more.into())
                )),
            }
            match self.missing() {
                0 => {}
                1 => said.push(
                    "1 message was copied and is not at the destination any more.".to_owned(),
                ),
                more => said.push(format!(
                    "{} messages were copied and are not at the destination any more.",
                    grouped(more)
                )),
            }
            for code in ["SOURCE_CHANGED", "NOT_CHECKED"] {
                let codes = mailboxes.iter().filter_map(|row| row.error_code.as_ref());
                let error = codes.map(explained).find(|error| error.code == code);
                said.extend(error.map(|error| format!("{} {}", error.diagnosis, error.suggestion)));
            }
        }
        let ended = |row: &Mailbox| {
            matches!(
                row.status,
                MailboxStatus::Completed | MailboxStatus::Partial
            )
        };
        if !mailboxes.iter().all(ended) {
            let open = "This run did not finish, so these numbers may not hold every message.";
            said.push(open.to_owned());
            if job.run_no > 1 {
                let earlier =
                    "They can also hold messages of an earlier run that this run did not look at.";
                said.push(earlier.to_owned());
            }
        }
        match mailboxes
            .iter()
            .filter(|row| row.started_at.is_none())
            .count()
        {
            0 => {}
            1 => said.push("1 mailbox was not started in this run.".to_owned()),
            more => said.push(format!("{more} mailboxes were not started in this run.")),
        }
        let has_dates = job.since.is_some() || job.before.is_some();
        if has_dates || !job.include.is_empty() || !job.exclude.is_empty() {
            let part = "This migration was set to copy only a part of the mail. This report says nothing about the rest. \
                        Check it before you delete the old mailbox.";
            said.push(part.to_owned());
        }
        if !is_safe {
            let which = if is_batch { "mailboxes" } else { "mailbox" };
            said.push(format!("{KEEP} {which} for now."));
        }
        if let Some(at) = results.checked_at.map(moment) {
            said.push(match results.matched {
                Some(_) => format!(
                    "Checked on {at}. Mail that reached the old mailbox later is not in this result."
                ),
                None => format!("The folders with numbers were compared on {at} or later."),
            });
        }
        said
    }

    /// Copied messages that the check did not find at the destination.
    pub fn missing(&self) -> i64 {
        let missing = self
            .results
            .folders
            .iter()
            .filter_map(|row| row.dest_missing);
        missing.map(i64::from).sum()
    }

    /// The sum of one of the live counts. `None` when a folder has no such number, or when folders are not in the list.
    pub fn total(&self, of: impl Fn(&FolderResult) -> Option<i32>) -> Option<i64> {
        self.results.matched?;
        let numbers = self.results.folders.iter();
        numbers.map(|row| of(row).map(i64::from)).sum()
    }
}

/// `27 December 2026 at 05:05 UTC`. The seconds only when there are some.
pub(crate) fn moment(at: OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    let (day, month, year) = (at.day(), at.month(), at.year());
    let seconds = match at.second() {
        0 => String::new(),
        seconds => format!(":{seconds:02}"),
    };
    format!(
        "{day} {month} {year} at {:02}:{:02}{seconds} UTC",
        at.hour(),
        at.minute()
    )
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

/// A job with 50,000 folders takes 150 MB while its report is read and made, 600 MB when each name has 1,000 letters: one
/// at a time.
static ONE_REPORT: Semaphore = Semaphore::const_new(1);

/// Waits for less than the 60 s that a request has, so that the answer can say why.
async fn turn() -> Result<SemaphorePermit<'static>, ApiError> {
    let turn = timeout(std::time::Duration::from_secs(45), ONE_REPORT.acquire()).await;
    // Nobody closes the semaphore.
    turn.ok().and_then(Result::ok).ok_or_else(|| ApiError {
        message: "Too many reports are made at the moment. Wait a moment, then try again."
            .to_owned(),
        retry_after: Some(std::time::Duration::from_secs(10)),
        ..ApiError::new(Code::RateLimited)
    })
}

/// A sheet that somebody signs holds no number that still moves. A job without any run has none.
fn check_ended(job: &Job) -> Result<(), ApiError> {
    if job.data_deleted_at.is_some() {
        return Err(ApiError::new(Code::DataDeleted));
    }
    let has_ended = matches!(
        job.status,
        JobStatus::Completed | JobStatus::Partial | JobStatus::Failed | JobStatus::Cancelled
    );
    if !has_ended || job.run_no == 0 {
        return Err(StoreError::InvalidState(job.status).into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReportQuery {
    format: Option<String>,
}

/// What the last run has done and counted, as a file to keep or to sign. Only when the run has ended.
#[utoipa::path(get, path = "/api/v1/migrations/{id}/report", params(
    ("id" = Uuid, Path),
    ("format" = Option<String>, Query, description = "`csv` or `pdf`, in any letter case. `csv` when it is left out"),
), responses(
    (status = 200, description = "An attachment", content((String = "text/csv"), (String = "application/pdf"))),
    (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody), (status = 429, body = ApiErrorBody),
))]
pub(crate) async fn report(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    Query(query): Query<ReportQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let format = query.format.map(|format| format.to_lowercase());
    let (is_pdf, kind) = match format.as_deref() {
        None | Some("csv") => (false, "text/csv; charset=utf-8"),
        Some("pdf") => (true, "application/pdf"),
        Some(_) => return Err(ApiError::new(Code::InvalidFormat)),
    };
    check_ended(&app.store.job(access(&user), id).await?)?;
    // Before the numbers are read: a request that waits holds nothing.
    let turn = turn().await?;
    let run = load(&app, access(&user), id).await?;
    // A new run can have begun meanwhile.
    check_ended(&run.job)?;
    let connections = app.store.view(access(&user), id).await?.connections;
    let is_work_mail = |spec: &ConnectionSpec| matches!(spec, ConnectionSpec::WorkMail { .. });
    let is_work_mail = connections.iter().any(|info| is_work_mail(&info.spec));
    let from = run.job.from.map_or("", |from| from.label(is_work_mail));
    let way = [from, run.job.to.map_or("", |to| to.label(false))];
    let made = spawn_blocking(move || {
        // Goes with the work: a person who no longer waits does not end it.
        let _turn = turn;
        if is_pdf {
            verification_pdf(&run, way)
        } else {
            Ok(verification_csv(&run, way).into_bytes())
        }
    });
    let file = match made.await {
        Ok(Ok(file)) => file,
        Ok(Err(error)) => {
            tracing::error!("a report cannot be made: {error}");
            return Err(ApiError::new(Code::Internal));
        }
        // Without its text, which can hold the name of a folder. The hook of the program has logged the place.
        Err(_) => return Err(ApiError::new(Code::Internal)),
    };
    let end = if is_pdf { "pdf" } else { "csv" };
    let name = format!("attachment; filename=\"emaigrator-report-{id}.{end}\"");
    let head = [(CONTENT_TYPE, kind.to_owned()), (CONTENT_DISPOSITION, name)];
    Ok((head, file))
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

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use tokio::time::{Instant, timeout};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn who_gets_no_turn_is_told_to_come_back() {
        let first = turn().await.unwrap();
        let start = Instant::now();
        let late = timeout(std::time::Duration::from_secs(59), turn()).await;
        let refused = late.expect("before the route itself gives up").unwrap_err();
        assert_eq!(refused.code, Code::RateLimited);
        assert!(refused.retry_after.is_some());
        assert_eq!(start.elapsed().as_secs(), 45);
        drop(first);
        drop(turn().await.unwrap());
    }

    #[test]
    fn a_moment_has_seconds_only_when_there_are_some() {
        let at = datetime!(2026-02-01 08:00 +2);
        assert_eq!(moment(at), "1 February 2026 at 06:00 UTC");
        let at = datetime!(2026-02-01 08:00:05.9 UTC);
        assert_eq!(moment(at), "1 February 2026 at 08:00:05 UTC");
    }
}
