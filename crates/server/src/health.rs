//! What a container, a load balancer and `emaigrator health` ask.

use std::{sync::Arc, time::Duration};

use axum::{Extension, Json, extract::State, http::StatusCode};
use emaigrator_engine::StoreError;
use tokio::{
    sync::Mutex,
    time::{Instant, sleep_until, timeout},
};

use crate::{
    AppState,
    error::{ApiError, Code},
    wire::{ApiErrorBody, Health},
};

/// The pool alone waits 30 s for a database that is away.
const LIMIT: Duration = Duration::from_secs(2);

/// Between two questions to the database. Everyone may ask, and the engine needs the connections.
const PAUSE: Duration = Duration::from_secs(1);

const OK: Json<Health> = Json(Health { status: "ok" });

/// When the database was asked last, and if its answer was good. The lock is held during a question.
#[derive(Clone, Default)]
pub struct Last(Arc<Mutex<Option<(Instant, bool)>>>);

impl Last {
    /// One question at a time, and one in each `PAUSE`. A good answer counts for that long, a bad one is asked again.
    async fn ask(
        &self,
        question: impl Future<Output = Result<(), StoreError>>,
    ) -> Result<(), StoreError> {
        let mut last = self.0.lock().await;
        if let Some((at, good)) = *last {
            if good && at.elapsed() < PAUSE {
                return Ok(());
            }
            sleep_until(at + PAUSE).await;
        }
        // Also for a question that is given up.
        *last = Some((Instant::now(), false));
        question.await?;
        *last = Some((Instant::now(), true));
        Ok(())
    }
}

/// The process answers.
#[utoipa::path(get, path = "/health/live", responses((status = 200, body = Health)))]
pub async fn live() -> Json<Health> {
    OK
}

/// Database, schema and key are fine.
#[utoipa::path(get, path = "/health", responses((status = 200, body = Health), (status = 503, body = ApiErrorBody)))]
pub async fn health(
    State(app): State<AppState>,
    Extension(last): Extension<Last>,
) -> Result<Json<Health>, (StatusCode, ApiError)> {
    let ready = timeout(LIMIT, last.ask(app.store.ready())).await;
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use futures_util::future::join_all;
    use tokio::time::sleep;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_database_is_asked_once_a_second_at_most() {
        let last = Last::default();
        let (asked, open) = (&Cell::new(0), &Cell::new(0));
        let ask = |good: bool| {
            last.ask(async move {
                asked.set(asked.get() + 1);
                open.set(open.get() + 1);
                assert_eq!(open.get(), 1);
                sleep(Duration::from_millis(300)).await;
                open.set(open.get() - 1);
                good.then_some(()).ok_or(StoreError::NotFound)
            })
        };
        let begin = Instant::now();
        for answer in join_all((0..20).map(|_| ask(true))).await {
            answer.unwrap();
        }
        assert_eq!((asked.get(), begin.elapsed().as_millis()), (1, 300));
        sleep(Duration::from_millis(999)).await;
        ask(false).await.unwrap();
        assert_eq!(asked.get(), 1);
        sleep(Duration::from_millis(1)).await;
        ask(false).await.unwrap_err();
        assert_eq!((asked.get(), begin.elapsed().as_millis()), (2, 1_600));
        // Not the bad answer again, and not at once.
        ask(true).await.unwrap();
        assert_eq!((asked.get(), begin.elapsed().as_millis()), (3, 2_600));

        // Given up, as at `LIMIT`.
        sleep(PAUSE).await;
        let short = Duration::from_millis(100);
        assert!(timeout(short, ask(true)).await.is_err());
        open.set(0);
        ask(false).await.unwrap_err();
        assert_eq!(asked.get(), 5);
    }
}
