//! The HTTP API, and the reports it shares with the command line.

pub mod error;
mod headers;
mod health;
mod openapi;
pub mod report;
mod router;
mod state;
pub mod web;
pub mod wire;

pub use headers::csrf;
pub use openapi::openapi_json;
pub use router::router;
pub use state::AppState;
