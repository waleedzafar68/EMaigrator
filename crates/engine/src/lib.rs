//! Runs migrations.

#[doc(hidden)]
pub mod control;
mod draft;
mod events;
mod finish;
mod jobs;
#[cfg(feature = "key-vault")]
mod keyvault;
#[doc(hidden)]
pub mod ledger;
mod mail;
mod metrics;
mod people;
#[doc(hidden)]
pub mod queue;
mod results;
mod retention;
mod runner;
#[doc(hidden)]
pub mod secrets;
mod store;
mod view;

use std::time::Duration;

pub use control::{BadAnswers, Resolution, check_answers};
pub use draft::{NewConnection, Pair, Scope};
pub use events::{Event, JobProgress};
pub use jobs::{Counts, Job, Mailbox};
pub use mail::{Mail, Mailer, NO_ANSWER, smtp_mailer};
pub use people::{LoginError, Person, SessionToken, User, password_problem};
pub use results::{AuditFilter, AuditRow, FolderResult, Results};
#[doc(hidden)]
pub use retention::{keep, sweep};
pub use runner::{Engine, sql_state};
#[doc(hidden)]
pub use runner::{LeaseGuard, Rate, Timing, elapsed};
pub use secrets::{KeyWrapper, MissingSecret, NoKey, SecretError, key_wrapper, open, seal};
pub use store::{Page, Store, StoreError};
pub use view::{ConnectionInfo, JobView};

pub const LEASE: Duration = Duration::from_secs(60);
pub const HEARTBEAT: Duration = Duration::from_secs(20);
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
/// Without a renewal for this long, a worker stops its own work.
pub const GIVE_UP: Duration = Duration::from_secs(45);
pub const POLL: Duration = Duration::from_secs(2);
