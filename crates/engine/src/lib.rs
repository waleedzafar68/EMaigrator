//! Runs migrations.

mod jobs;
#[doc(hidden)]
pub mod secrets;
mod store;

pub use jobs::{Counts, Job, Mailbox};
pub use secrets::{KeyWrapper, SecretError};
pub use store::{Page, Store, StoreError};

// Named so Cargo counts it as used until a task here needs the connector types.
use emaigrator_connectors as _;
