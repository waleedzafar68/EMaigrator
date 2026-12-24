//! Fakes and fixtures for tests.

mod db;
mod fault;
mod graph;
mod message;

pub use db::database;
pub use fault::Fault;
pub use graph::{FakeGraph, StoredMessage};
pub use message::message;
