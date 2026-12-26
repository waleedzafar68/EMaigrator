//! Fakes and fixtures for tests.

mod db;
mod fault;
mod graph;
mod imap;
mod message;
mod scan;

pub use db::database;
pub use fault::Fault;
pub use graph::{FakeGraph, StoredFile, StoredMessage};
pub use imap::FakeImap;
pub use message::message;
pub use scan::columns_holding;
