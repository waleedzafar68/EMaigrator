//! All routes, and the layers around them.

use axum::{
    Extension, Router,
    extract::DefaultBodyLimit,
    middleware::from_fn,
    response::{IntoResponse, Response},
    routing::get,
};
use emaigrator_core::Settings;
use tower_http::catch_panic::CatchPanicLayer;
use utoipa::OpenApi;
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::{
    AppState,
    error::{ApiError, Code, answer},
    headers::protect,
    health,
    openapi::{Document, document},
    web,
};

const BODY_LIMIT: usize = 1024 * 1024;

/// Every route of CONTRACTS section 9.
pub(crate) fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(Document::openapi())
        .routes(routes!(health::live))
        .routes(routes!(health::health))
}

/// The whole server, with its security headers. An address that it does not know is an error 404.
pub fn router(state: AppState) -> Router {
    let settings = state.settings.clone();
    let (routes, _) = api().split_for_parts();
    let routes = routes
        .route("/openapi.json", get(document))
        .layer(Extension(health::Last::default()))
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
