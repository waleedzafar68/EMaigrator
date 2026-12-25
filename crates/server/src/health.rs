//! What a container, a load balancer and `emaigrator health` ask.

use std::{sync::Arc, time::Duration};

use axum::{Extension, Json, extract::State, http::StatusCode};
use emaigrator_engine::{StoreError, sql_state};
use tokio::{
    sync::Mutex,
    time::{Instant, timeout},
};
use tracing::Instrument;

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

/// When the last question to the database ended, and if its answer was good. The lock is held during a question.
#[derive(Clone, Default)]
pub struct Last(Arc<Mutex<Option<(Instant, bool)>>>);

impl Last {
    /// The answer counts for everybody until `PAUSE` is over. Then the next caller asks.
    async fn good(
        &self,
        question: impl Future<Output = Result<(), StoreError>> + Send + 'static,
    ) -> bool {
        let mut last = self.0.clone().lock_owned().await;
        if let Some((at, good)) = *last
            && at.elapsed() < PAUSE
        {
            return good;
        }
        let asked = async move {
            let good = match timeout(LIMIT, question).await {
                Ok(Ok(())) => true,
                Ok(Err(error)) => {
                    let code = sql_state(&error);
                    tracing::error!(code, "the database is not well: {error}");
                    false
                }
                Err(_) => {
                    tracing::error!("the database gave no answer within {LIMIT:?}");
                    false
                }
            };
            *last = Some((Instant::now(), good));
            good
        };
        // A task of its own: others wait for this answer, also when the caller that asked leaves.
        tokio::spawn(asked.in_current_span()).await.unwrap_or(false)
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
    if last.good(async move { app.store.ready().await }).await {
        return Ok(OK);
    }
    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        ApiError::new(Code::Internal),
    ))
}

#[cfg(test)]
mod tests {
    use std::{future::pending, sync::Mutex as Plain};

    use futures_util::future::join_all;
    use tokio::{spawn, time::sleep};

    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The database is away for 3 s, and many ask all the time.
    #[tokio::test(start_paused = true)]
    async fn the_database_is_asked_once_a_second_and_a_repair_is_seen() {
        let (last, open) = (Last::default(), Arc::new(Mutex::new(())));
        // Begin and end of each question.
        let asked = Arc::new(Plain::new(Vec::new()));
        let begin = Instant::now();
        let callers = (0..120).map(|n| {
            let (last, open, asked) = (last.clone(), open.clone(), asked.clone());
            spawn(async move {
                sleep(ms(50) * n).await;
                let came = Instant::now();
                let question = async move {
                    let since = begin.elapsed();
                    let _one = open.try_lock().expect("one question at a time");
                    sleep(ms(60)).await;
                    asked.lock().unwrap().push((since, begin.elapsed()));
                    let well = since >= ms(3_000);
                    well.then_some(()).ok_or(StoreError::NotFound)
                };
                let good = last.good(question).await;
                (begin.elapsed(), good, came.elapsed())
            })
        });
        let callers: Vec<_> = callers.collect();
        let answers = join_all(callers).await;
        let answers = answers.into_iter().map(Result::unwrap);
        let answers: Vec<_> = answers.collect();
        for &(at, good, _) in &answers {
            assert!(good || at < ms(5_000), "still bad after {at:?}");
            assert!(!good || at >= ms(3_000), "good after {at:?}");
        }
        let slowest = answers.iter().map(|(.., took)| took).max();
        assert!(slowest <= Some(&ms(60)), "{slowest:?}");
        let asked = asked.lock().unwrap();
        assert!((5..=6).contains(&asked.len()), "{asked:?}");
        for two in asked.windows(2) {
            assert!(two[1].0 >= two[0].1 + PAUSE, "{two:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_without_an_answer_is_a_bad_answer_for_all() {
        let last = Last::default();
        let begin = Instant::now();
        // The one that asks leaves, and the others still wait for the same question.
        let first = timeout(ms(500), last.good(pending())).await;
        assert!(first.is_err());
        assert!(!last.good(async { panic!("a second question") }).await);
        assert_eq!(begin.elapsed(), LIMIT);
        sleep(PAUSE).await;
        // The full time again.
        let slow = async {
            sleep(ms(1_900)).await;
            Ok(())
        };
        assert!(last.good(slow).await);
    }
}
