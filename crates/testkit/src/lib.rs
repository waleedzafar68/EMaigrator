//! Fakes and fixtures for tests.

mod fault;
mod graph;
mod message;

pub use fault::Fault;
pub use graph::{FakeGraph, StoredMessage};
pub use message::message;
