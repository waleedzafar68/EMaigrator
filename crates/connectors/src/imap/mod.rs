//! IMAP: a mailbox that is read and never changed, and one that takes mail.

mod client;
mod destination;
mod parse;
mod source;

use std::{pin::Pin, sync::Arc, time::Duration};

use emaigrator_core::{
    AuthMethod, ErrorClass, ImapSettings, MailDestination, MailError, MailSource,
};
use secrecy::SecretString;
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) use client::{Server, trust};
pub(crate) use destination::ImapDestination;
pub(crate) use parse::{not_too_heavy, part_equal_paths, path_from};
pub(crate) use source::ImapSource;

use self::client::{dialer, error};
use crate::{ConnectionSpec, Endpoint, ImapTls, Pacer};

/// The server of an IMAP connection. `None` for another provider.
pub(crate) fn server(spec: &ConnectionSpec) -> Option<Server> {
    match spec {
        ConnectionSpec::WorkMail { region, .. } => Some(Server {
            host: format!("imap.mail.{region}.awsapps.com"),
            port: 993,
            tls: ImapTls::Implicit,
        }),
        ConnectionSpec::Imap {
            host, port, tls, ..
        } => Some(Server {
            host: host.clone(),
            port: *port,
            tls: *tls,
        }),
        ConnectionSpec::Graph { .. } | ConnectionSpec::Gmail { .. } => None,
    }
}

/// Signs in once, and waits for a permit of the pacer first. The source holds one session and one
/// permit for as long as it is open.
pub async fn open(
    at: &Endpoint,
    settings: &ImapSettings,
    pacer: Arc<Pacer>,
) -> Result<Box<dyn MailSource>, MailError> {
    let source = mailbox(at, settings, pacer, Limits::default()).await?;
    Ok(Box::new(source))
}

/// The mailbox itself, signed in, for either side.
pub(crate) async fn mailbox(
    at: &Endpoint,
    settings: &ImapSettings,
    pacer: Arc<Pacer>,
    limits: Limits,
) -> Result<ImapSource, MailError> {
    let config = || error(ErrorClass::Fatal, "imap:config");
    if at.credential.auth != AuthMethod::ImapBasic {
        return Err(config());
    }
    let server = server(&at.spec).ok_or_else(config)?;
    let label = server.to_string();
    let dial = dialer(server, settings, limits.idle)?;
    let account = at.mailbox.as_str().to_owned();
    let secret = at.credential.secret.clone();
    let source = ImapSource::new(label, dial, account, secret, pacer, limits);
    source.sign_in().await?;
    Ok(source)
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Longest time without a byte in either direction.
    pub idle: Duration,
    /// Longest answer line in bytes. A line with a body has the limit `response`.
    pub line: u32,
    /// Largest answer in bytes. `open` reads a body as one answer.
    pub response: u32,
    /// How long a listing of the folders may count their mail. `None`: until all are counted.
    pub counting: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(120),
            line: 8 * 1024 * 1024,
            response: 200 * 1024 * 1024,
            counting: None,
        }
    }
}

#[doc(hidden)]
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// A connection with its TLS done.
#[doc(hidden)]
pub struct Dialed {
    pub io: Box<dyn Stream>,
    /// `false` after STARTTLS: the server has greeted before.
    pub greets: bool,
}

#[doc(hidden)]
pub type Dialer =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Dialed, MailError>> + Send>> + Send + Sync>;

/// [`open`] over any stream, for tests with a scripted server.
#[doc(hidden)]
pub async fn open_over(
    dial: Dialer,
    account: &str,
    secret: SecretString,
    pacer: Arc<Pacer>,
    limits: Limits,
) -> Result<Box<dyn MailSource>, MailError> {
    let label = "scripted".to_owned();
    let source = ImapSource::new(label, dial, account.to_owned(), secret, pacer, limits);
    source.sign_in().await?;
    Ok(Box::new(source))
}

/// The other side of [`open_over`].
#[doc(hidden)]
pub async fn write_over(
    dial: Dialer,
    account: &str,
    secret: SecretString,
    pacer: Arc<Pacer>,
    limits: Limits,
) -> Result<Box<dyn MailDestination>, MailError> {
    let label = "scripted".to_owned();
    let mailbox = ImapSource::new(label, dial, account.to_owned(), secret, pacer, limits);
    mailbox.sign_in().await?;
    Ok(Box::new(ImapDestination::new(Arc::new(mailbox))))
}
