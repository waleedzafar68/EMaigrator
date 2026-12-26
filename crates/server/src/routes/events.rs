//! The event stream behind the dashboard and the run screen.

use std::time::Duration;

use axum::{
    extract::State,
    response::{IntoResponse, Sse, sse},
};
use axum_extra::extract::{Query, QueryRejection};
use emaigrator_engine::{Event, JobProgress, SessionToken, Store, StoreError};
use futures_util::stream::{self, BoxStream, StreamExt};
use serde::Deserialize;
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, Code},
    routes::draft::access,
    session::SignedIn,
    wire::{
        self, ApiErrorBody, PreflightEnd, PreflightEvent, ProgressEvent, SessionExpired, Snapshot,
        SnapshotMigration, StatusEvent, StreamEvents,
    },
};

/// Between two questions whether the session is still open. Each one also renews its idle time.
const ASK: Duration = Duration::from_secs(5);
/// For the answer. A stream that may be over must not go on.
const ANSWER: Duration = Duration::from_secs(10);
/// Between two comments, because proxies close a silent connection.
const COMMENT: Duration = Duration::from_secs(15);
/// Streams that may be open in this process: half of its connections. The rest is for everything else.
static PLACES: Semaphore = Semaphore::const_new(256);
/// For a page that finds no place.
const TRY_AGAIN: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Followed {
    #[serde(default)]
    migration_id: Vec<Uuid>,
}

/// `snapshot` first, then what changes. Without `migrationId`: the 500 newest jobs, and each one made later.
#[utoipa::path(get, path = "/api/v1/events", params(
    ("migrationId" = Option<Vec<Uuid>>, Query, description = "Only these jobs. May be repeated."),
), responses(
    (status = 200, body = StreamEvents, content_type = "text/event-stream",
        description = "Each event has a name and its data: one field of this type."),
    (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 429, body = ApiErrorBody),
))]
pub(crate) async fn events(
    SignedIn { user, token }: SignedIn,
    State(app): State<AppState>,
    query: Result<Query<Followed>, QueryRejection>,
) -> Result<impl IntoResponse, ApiError> {
    let Ok(Query(Followed { migration_id: jobs })) = query else {
        return Err(ApiError::new(Code::NotFound));
    };
    let place = PLACES.try_acquire().map_err(|_| ApiError {
        message: "Too many pages follow the migrations at the moment.".to_owned(),
        retry_after: Some(TRY_AGAIN),
        ..ApiError::new(Code::RateLimited)
    })?;
    let jobs = (!jobs.is_empty()).then_some(jobs);
    let mut events = app.store.events(access(&user), jobs);
    // Before the answer starts, so a job that is not there is still 404.
    let first = events.next().await.ok_or(StoreError::NotFound)??;
    let open = Open {
        store: app.store,
        token,
        events,
        asked: Instant::now(),
        _place: place,
    };
    let rest = stream::unfold(Some(open), async |open| open?.next().await);
    let all = stream::iter([event(first)]).chain(rest);
    let comments = sse::KeepAlive::new().interval(COMMENT);
    Ok((
        [("x-accel-buffering", "no")],
        Sse::new(all).keep_alive(comments),
    ))
}

struct Open {
    store: Store,
    token: SessionToken,
    events: BoxStream<'static, Result<Event, StoreError>>,
    /// When the session was last known to be open.
    asked: Instant,
    _place: SemaphorePermit<'static>,
}

type Sent = Result<sse::Event, axum::Error>;

impl Open {
    /// The next event, and the stream unless that was the last one.
    async fn next(mut self) -> Option<(Sent, Option<Self>)> {
        loop {
            let due = self.asked + ASK;
            // Asked first: a browser that read nothing for an hour gets no more events of a session that is over.
            if Instant::now() < due
                && let Ok(next) = timeout_at(due, self.events.next()).await
            {
                // The page opens a new stream after an error.
                return Some((event(next?.ok()?), Some(self)));
            }
            // On a task of its own. Nobody drives this stream while the browser does not read, and a question that
            // was begun would keep its connection to the database.
            let (store, token) = (self.store.clone(), self.token.clone());
            let asked = async move { timeout(ANSWER, store.session(&token)).await };
            let asked = tokio::spawn(asked).await.ok()?.ok()?;
            if asked.ok()?.is_none() {
                let expired = named("session-expired", SessionExpired {});
                return Some((expired, None));
            }
            self.asked = Instant::now();
        }
    }
}

fn named(name: &str, data: impl serde::Serialize) -> Sent {
    sse::Event::default().event(name).json_data(data)
}

fn event(event: Event) -> Sent {
    match event {
        Event::Snapshot(jobs) => {
            let migrations = jobs
                .iter()
                .map(|JobProgress { view, .. }| SnapshotMigration {
                    id: view.job.id,
                    status: view.job.status,
                    mode: view.job.mode,
                    cancelling: view.job.cancelling,
                    progress: wire::progress(view),
                });
            let migrations = migrations.collect();
            named("snapshot", Snapshot { migrations })
        }
        Event::Progress(changed) => {
            let JobProgress { view, mailbox } = *changed;
            let changed = ProgressEvent {
                migration_id: view.job.id,
                mode: view.job.mode,
                cancelling: view.job.cancelling,
                progress: wire::progress(&view),
                mailbox: mailbox.as_ref().map(wire::mailbox),
            };
            named("progress", changed)
        }
        Event::Preflight { job, error } => {
            let state = match error {
                None => PreflightEnd::Done,
                Some(_) => PreflightEnd::Failed,
            };
            let ended = PreflightEvent {
                migration_id: job,
                state,
                error: error.as_ref().map(wire::explained),
            };
            named("preflight", ended)
        }
        Event::Status { job, status } => {
            let migration_id = job;
            let changed = StatusEvent {
                migration_id,
                status,
            };
            named("status", changed)
        }
    }
}
