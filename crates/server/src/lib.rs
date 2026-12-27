//! The HTTP API, and the reports it shares with the command line.

pub mod ai;
pub mod error;
mod headers;
mod health;
mod openapi;
pub mod pairs_csv;
pub mod report;
mod router;
mod routes;
mod session;
mod state;
pub mod web;
pub mod wire;

pub use headers::csrf;
pub use openapi::openapi_json;
pub use router::router;
pub use session::{Admin, SignedIn, client_address, trusted_proxies};
pub use state::AppState;
