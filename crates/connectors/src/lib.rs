//! Mail provider connectors.

mod factory;
mod spec;

pub use factory::{BaseUrls, ConnectorFactory, Credential, Endpoint, StartError};
pub use spec::{ConnectionSpec, FieldErrors, ImapTls};
