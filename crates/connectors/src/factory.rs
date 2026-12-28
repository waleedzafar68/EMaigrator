//! How the engine gets a connector.

use async_trait::async_trait;
use emaigrator_core::{Account, AuthMethod, MailDestination, MailError, MailSource, Probe, Side};
use secrecy::SecretString;

use crate::ConnectionSpec;

/// `secret`: the password, the client secret, or the whole service-account JSON.
#[derive(Clone, Debug)]
pub struct Credential {
    pub auth: AuthMethod,
    pub secret: SecretString,
}

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub spec: ConnectionSpec,
    pub credential: Credential,
    pub mailbox: Account,
}

/// The seam between engine and connectors. Tests replace servers, not this trait, except in engine unit tests.
#[async_trait]
pub trait ConnectorFactory: Send + Sync {
    async fn source(&self, at: &Endpoint) -> Result<Box<dyn MailSource>, MailError>;
    async fn destination(&self, at: &Endpoint) -> Result<Box<dyn MailDestination>, MailError>;
    /// Signs in and lists folders. Changes nothing. Graph as destination also proves the right to write:
    /// POST `/mailFolders` with an empty name is refused with 403 without the right and with 400 with it.
    /// An IMAP destination makes the folder `EMaigrator test`, puts one message into it and deletes the folder.
    async fn probe(&self, side: Side, at: &Endpoint) -> Result<Probe, MailError>;
}

#[derive(thiserror::Error, Debug)]
#[error("{0}")]
pub struct StartError(pub String);

/// Production values by default. Only tests set others: there is no setting for them, so a user cannot point the server at an inner host.
#[derive(Clone, Debug)]
pub struct BaseUrls {
    pub graph: String,
    pub graph_login: String,
    pub google: String,
    pub google_token: String,
}

impl Default for BaseUrls {
    fn default() -> Self {
        Self {
            graph: "https://graph.microsoft.com".into(),
            graph_login: "https://login.microsoftonline.com".into(),
            google: "https://gmail.googleapis.com".into(),
            google_token: "https://oauth2.googleapis.com/token".into(),
        }
    }
}
