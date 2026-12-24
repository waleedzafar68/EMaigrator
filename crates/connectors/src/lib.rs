//! Mail provider connectors.

mod factory;
mod hostguard;
pub mod http;
mod pacer;
mod spec;

pub use factory::{BaseUrls, ConnectorFactory, Credential, Endpoint, StartError};
pub use pacer::{Pacer, Permit, Rates};
pub use spec::{ConnectionSpec, FieldErrors, ImapTls};

// Named so Cargo counts it as used until the fakes of the next tasks need it.
#[cfg(test)]
use emaigrator_testkit as _;
