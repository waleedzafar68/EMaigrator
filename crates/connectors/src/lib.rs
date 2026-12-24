//! Mail provider connectors.

mod factory;
pub mod graph;
mod hostguard;
pub mod http;
mod pacer;
mod spec;

pub use factory::{BaseUrls, ConnectorFactory, Credential, Endpoint, StartError};
pub use pacer::{Pacer, Permit, Rates};
pub use spec::{ConnectionSpec, FieldErrors, ImapTls};
