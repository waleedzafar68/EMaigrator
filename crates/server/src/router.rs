//! All routes, and the layers around them.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Router,
    extract::{DefaultBodyLimit, Request, State},
    middleware::{Next, from_fn, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::get,
};
use emaigrator_core::Settings;
use ipnet::IpNet;
use tokio::time::timeout;
use tower_http::catch_panic::CatchPanicLayer;
use utoipa::OpenApi;
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::{
    AppState,
    error::{ApiError, Code, answer},
    headers::protect,
    health,
    openapi::{Document, document},
    routes::{auth, control, draft, events, people, providers, results},
    session::trusted_proxies,
    web,
};

const BODY_LIMIT: usize = 1024 * 1024;
/// For whoever has no session.
const OPEN_BODY_LIMIT: usize = 16 * 1024;
/// Until the head of an answer.
pub(crate) const ANSWER_TIME: Duration = Duration::from_mins(1);
/// For an upload, and for the sign-in to a slow mail server.
const LONG_ANSWER_TIME: Duration = Duration::from_mins(3);

/// Every route of CONTRACTS section 9.
pub(crate) fn api() -> OpenApiRouter<AppState> {
    let open = OpenApiRouter::new()
        .routes(routes!(auth::register))
        .routes(routes!(auth::login))
        .routes(routes!(auth::reset_request))
        .routes(routes!(auth::reset))
        .layer(DefaultBodyLimit::max(OPEN_BODY_LIMIT));
    let timed = OpenApiRouter::new()
        .routes(routes!(auth::logout))
        .routes(routes!(auth::me))
        .routes(routes!(auth::invite))
        .routes(routes!(people::people))
        .routes(routes!(people::set_admin, people::remove))
        .routes(routes!(providers::list_providers))
        .routes(routes!(draft::create, draft::list))
        .routes(routes!(draft::show, draft::discard))
        .routes(routes!(draft::set_endpoints))
        .routes(routes!(draft::set_mode))
        .routes(routes!(draft::set_connection))
        .routes(routes!(draft::mailboxes))
        .routes(routes!(control::start_preflight, control::preflight))
        .routes(routes!(control::approve))
        .routes(routes!(control::pause))
        .routes(routes!(control::resume))
        .routes(routes!(control::cancel))
        .routes(routes!(control::rerun))
        .routes(routes!(control::reconcile))
        .routes(routes!(results::results))
        .routes(routes!(results::explain))
        .routes(routes!(results::audit))
        .routes(routes!(results::report))
        .routes(routes!(results::delete_data))
        .routes(routes!(events::events))
        .merge(open)
        .layer(from_fn_with_state(ANSWER_TIME, in_time));
    let slow = OpenApiRouter::new()
        .routes(routes!(draft::test_connection))
        .routes(routes!(draft::set_scope))
        .layer(from_fn_with_state(LONG_ANSWER_TIME, in_time));
    OpenApiRouter::with_openapi(Document::openapi())
        .routes(routes!(health::live))
        .routes(routes!(health::health))
        .merge(timed)
        .merge(slow)
}

/// Drops a handler that takes too long, and with it the database connection that it holds.
async fn in_time(State(limit): State<Duration>, request: Request, next: Next) -> Response {
    let answer = timeout(limit, next.run(request)).await;
    answer.unwrap_or_else(|_| {
        tracing::error!("no answer within {limit:?}");
        ApiError::new(Code::Internal).into_response()
    })
}

/// The whole server, with its security headers. An address that is no route goes to the web app.
pub fn router(state: AppState) -> Router {
    let settings = state.settings.clone();
    let (routes, _) = api().split_for_parts();
    // `serve` has refused a list with a bad entry. Without it no proxy is believed.
    let trusted: Arc<[IpNet]> = trusted_proxies(&settings).unwrap_or_default().into();
    let routes = routes
        .route("/openapi.json", get(document))
        .layer(Extension(health::Last::default()))
        .layer(Extension(trusted))
        .fallback(web::page::<web::WebApp>);
    layers(routes.with_state(state), &settings)
}

/// From the inside out. An error of any of them gets its body in `answer`.
pub(crate) fn layers(routes: Router, settings: &Settings) -> Router {
    // Without the text of the panic. The hook of the program logs the place.
    let panicked = |_| -> Response { ApiError::new(Code::Internal).into_response() };
    let routes = routes
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(CatchPanicLayer::custom(panicked));
    protect(routes, settings).layer(from_fn(answer))
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::header::CACHE_CONTROL, routing::post};
    use futures_util::{StreamExt, stream};
    use serde_json::json;
    use tokio::time::{Instant, sleep};
    use tower::ServiceExt;

    use super::*;

    const LIMIT: Duration = Duration::from_millis(50);

    async fn ask(path: &str) -> Response {
        let held = Arc::new(());
        let holds = held.clone();
        let late = move || {
            let holds = holds.clone();
            async move {
                sleep(LIMIT * 2).await;
                drop(holds);
            }
        };
        let long = async || {
            let end = stream::once(sleep(LIMIT * 2)).map(|()| Ok::<_, axum::Error>("end"));
            Body::from_stream(end)
        };
        let routes = Router::new()
            .route("/api/v1/late", get(late))
            .route("/api/v1/stream", get(long))
            .route("/api/v1/own", get(async || [(CACHE_CONTROL, "private")]))
            .route("/api/v1/post", post(async || ()))
            .route("/other", get(async || ()))
            .layer(from_fn_with_state(LIMIT, in_time));
        let settings = json!({ "database": { "url": "postgres://localhost/none" }, "secrets": {} });
        let settings = serde_json::from_value(settings).unwrap();
        let request = Request::builder().uri(path).body(Body::empty()).unwrap();
        let answer = layers(routes, &settings).oneshot(request).await.unwrap();
        // The handler is gone with all that it held.
        assert_eq!(Arc::strong_count(&held), 1, "{path}");
        answer
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_handler_is_dropped_and_a_long_stream_is_not() {
        let since = Instant::now();
        let late = ask("/api/v1/late").await;
        assert_eq!(late.status(), 500);
        assert_eq!(since.elapsed(), LIMIT);
        let body = axum::body::to_bytes(late.into_body(), usize::MAX).await;
        let body: serde_json::Value = serde_json::from_slice(&body.unwrap()).unwrap();
        assert_eq!(body["code"], "INTERNAL");

        let long = ask("/api/v1/stream").await;
        assert_eq!(long.status(), 200);
        let body = axum::body::to_bytes(long.into_body(), usize::MAX).await;
        assert_eq!(body.unwrap(), "end");
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_of_the_api_is_stored_unless_a_route_says_so() {
        for (path, status, stored) in [
            ("/api/v1/stream", 200, Some("no-store")),
            ("/api/v1/own", 200, Some("private")),
            ("/api/v1/late", 500, Some("no-store")),
            ("/api/v1/post", 404, Some("no-store")),
            ("/api/v1/nope", 404, Some("no-store")),
            ("/other", 200, None),
        ] {
            let answer = ask(path).await;
            assert_eq!(answer.status(), status, "{path}");
            let sent = answer.headers().get(CACHE_CONTROL);
            assert_eq!(sent.map(|value| value.to_str().unwrap()), stored, "{path}");
        }
    }
}
