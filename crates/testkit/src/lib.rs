//! Fakes and fixtures for tests.

mod db;
mod fault;
mod graph;
mod imap;
mod message;

pub use db::database;
pub use fault::Fault;
pub use graph::{FakeGraph, StoredMessage};
pub use imap::FakeImap;
pub use message::message;
