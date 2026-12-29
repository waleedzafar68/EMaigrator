//! The web app as the server hands it out, on a small folder of its own.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request},
};
use emaigrator_server::web::page;
use rust_embed::RustEmbed;
use tower::ServiceExt;

#[derive(RustEmbed)]
#[folder = "tests/web-dist"]
struct Small;

/// A folder without an index.html, as when the web app was not built.
#[derive(RustEmbed)]
#[folder = "tests/web-dist/assets"]
struct Nothing;

const PAGE: &str = include_str!("web-dist/index.html");
const SCRIPT: &str = include_str!("web-dist/assets/app-1.js");

async fn ask<E: RustEmbed + 'static>(method: Method, path: &str) -> (u16, HeaderMap, String) {
    let request = Request::builder().method(method).uri(path);
    let request = request.body(Body::empty()).unwrap();
    let app = Router::new().fallback(page::<E>);
    let (parts, body) = app.oneshot(request).await.unwrap().into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap().to_vec();
    let body = String::from_utf8(body).unwrap();
    (parts.status.as_u16(), parts.headers, body)
}

#[tokio::test]
async fn every_address_of_the_app_is_the_page() {
    let long = format!("/{}", "a".repeat(60_000));
    for path in [
        "/",
        "/migrations/abc/run",
        "/migrations/abc/run?tab=1",
        "/login",
        "/index.html",
        "/healthy",
        "/apiary",
        "//migrations",
        "/migrations/../../../Cargo.toml",
        "/%2e%2e/%2e%2e/Cargo.toml",
        "/a%00b",
        &long,
    ] {
        let (status, headers, body) = ask::<Small>(Method::GET, path).await;
        assert_eq!((status, body.as_str()), (200, PAGE), "{path}");
        assert_eq!(headers["content-type"], "text/html", "{path}");
        assert_eq!(headers["cache-control"], "no-cache", "{path}");
    }
}

#[tokio::test]
async fn a_file_with_a_hash_in_its_name_is_kept_for_a_year() {
    let (status, headers, body) = ask::<Small>(Method::GET, "/assets/app-1.js").await;
    assert_eq!((status, body.as_str()), (200, SCRIPT));
    assert_eq!(headers["content-type"], "text/javascript");
    let kept = "public, max-age=31536000, immutable";
    assert_eq!(headers["cache-control"], kept);
}

#[tokio::test]
async fn a_missing_file_or_route_is_never_the_page() {
    for path in [
        "/assets/gone.js",
        "/assets/../index.html",
        "/assets/",
        "/api",
        "/api/v1/nope",
        "//api/v1/nope",
        "/health/nope",
    ] {
        let (status, headers, body) = ask::<Small>(Method::GET, path).await;
        assert_eq!((status, body.as_str()), (404, ""), "{path}");
        assert!(!headers.contains_key("cache-control"), "{path}");
    }
}

#[tokio::test]
async fn only_get_and_head_have_a_page() {
    for (path, length) in [("/login", PAGE.len()), ("/assets/app-1.js", SCRIPT.len())] {
        let (status, headers, body) = ask::<Small>(Method::HEAD, path).await;
        assert_eq!((status, body.as_str()), (200, ""), "{path}");
        assert_eq!(headers["content-length"], length.to_string(), "{path}");
        for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
            let (status, _, body) = ask::<Small>(method, path).await;
            assert_eq!((status, body.as_str()), (404, ""), "{path}");
        }
    }
}

#[tokio::test]
async fn a_server_without_the_app_says_so() {
    let answer = page::<Nothing>(Method::GET, "/".parse().unwrap()).await;
    assert_eq!(
        answer.unwrap_err().message,
        "The web app is not part of this build. Run npm run build in web/."
    );
    for (path, status) in [("/", 404), ("/login", 404), ("/assets/gone.js", 404)] {
        assert_eq!(ask::<Nothing>(Method::GET, path).await.0, status, "{path}");
    }
}
