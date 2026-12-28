//! Fakes and fixtures for tests.

mod db;
mod fault;
mod gmail;
mod graph;
mod imap;
mod message;
mod scan;
mod smtp;

pub use db::database;
pub use fault::Fault;
pub use gmail::{FakeGmail, GmailMessage};
pub use graph::{FakeGraph, StoredFile, StoredMessage};
pub use imap::{FakeImap, ImapMessage};
pub use message::message;
pub use scan::columns_holding;
pub use smtp::{FakeSmtp, FakeTls};
