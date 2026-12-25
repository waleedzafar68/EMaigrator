//! What protects a browser: the security headers, and the check of where a change comes from.

use std::future::ready;

use axum::{
    Router,
    http::{HeaderName, HeaderValue, header},
    middleware::map_response,
    response::{IntoResponse, Response},
};
use emaigrator_core::Settings;
use tower_http::csrf::{ConfigError, CsrfLayer, ProtectionError};

use crate::error::{ApiError, Code};

/// The policy serves the page and the API.
const HEADERS: [(HeaderName, HeaderValue); 4] = [
    (
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    ),
    (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
    (
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    ),
    (
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; connect-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; \
             font-src 'self'; script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'",
        ),
    ),
];
const HSTS: HeaderValue = HeaderValue::from_static("max-age=31536000; includeSubDomains");

/// `Err`: no browser can have this origin. The settings refuse such a `public_url`.
pub fn csrf(public_url: &str) -> Result<CsrfLayer, ConfigError> {
    // A proxy may change `Host`, and then that is not the address that the browser knows.
    CsrfLayer::new().add_trusted_origin(public_url)
}

/// The security headers and the CSRF check around `routes`.
pub fn protect(routes: Router, settings: &Settings) -> Router {
    // Not the connection: behind a proxy that is always plain http.
    let https = settings.public_url.starts_with("https://");
    let hsts = https.then_some((header::STRICT_TRANSPORT_SECURITY, HSTS));
    let headers = move |mut response: Response| {
        for (name, value) in HEADERS.into_iter().chain(hsts.clone()) {
            response.headers_mut().insert(name, value);
        }
        ready(response)
    };
    let refused = |_: ProtectionError| {
        tracing::warn!("a change from a page at another address than public_url was refused");
        let message = "This page was opened at another address than the server expects. \
                       Open it at the address in public_url.";
        ApiError {
            message: message.to_owned(),
            ..ApiError::new(Code::Forbidden)
        }
        .into_response()
    };
    let csrf = csrf(&settings.public_url).unwrap_or_default();
    routes
        .layer(csrf.with_rejection_response(refused))
        .layer(map_response(headers))
}
