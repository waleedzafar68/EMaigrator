//! Fakes and fixtures for tests.

mod fault;
mod message;

pub use fault::Fault;
pub use message::message;

// Named so Cargo counts it as used until the fakes of phase 04 need it.
use emaigrator_connectors as _;
