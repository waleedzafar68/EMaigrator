//! The web app, which is part of the program.

use axum::{
    http::{Method, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

use crate::error::{ApiError, Code};

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
pub(crate) struct WebApp;

/// Any address that is no route. The app itself knows which page belongs to it.
pub async fn page<E: RustEmbed>(method: Method, uri: Uri) -> Result<Response, ApiError> {
    let missing = || ApiError::new(Code::NotFound);
    if method != Method::GET && method != Method::HEAD {
        return Err(missing());
    }
    let path = uri.path().trim_start_matches('/');
    let first = path.split('/').next();
    let file = match E::get(path) {
        Some(file) => file,
        None if matches!(first, Some("api" | "assets" | "health")) => return Err(missing()),
        None => E::get("index.html").ok_or_else(|| ApiError {
            message: "The web app is not part of this build. Run npm run build in web/.".to_owned(),
            ..missing()
        })?,
    };
    // Vite puts a hash of the content into every name in this folder.
    let cache = if first == Some("assets") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let headers = [
        (header::CONTENT_TYPE, file.metadata.mimetype()),
        (header::CACHE_CONTROL, cache),
    ];
    Ok((headers, file.data).into_response())
}
