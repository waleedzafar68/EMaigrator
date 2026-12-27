//! Mail provider connectors.

mod content_key;
mod factory;
pub mod gmail;
pub mod graph;
mod hostguard;
pub mod http;
pub mod imap;
mod pacer;
mod patience;
mod provider;
mod shipped;
mod spec;

pub use factory::{BaseUrls, ConnectorFactory, Credential, Endpoint, StartError};
pub use pacer::{Pacer, Permit, Rates};
pub use patience::Waits;
pub use provider::{ProviderInfo, providers};
pub use shipped::Connectors;
pub use spec::{ConnectionSpec, FieldErrors, ImapTls};
