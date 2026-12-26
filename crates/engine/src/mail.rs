//! The mail that tells a user about the end of a run, and the way to the mail server.

use std::{error::Error as _, fs, io, sync::Arc, time::Duration};

use async_trait::async_trait;
use emaigrator_core::{Account, ErrorClass, ErrorCode, MailError, SmtpSettings, SmtpTls};
use lettre::{
    Address, Message,
    address::Envelope,
    message::{
        Mailbox,
        header::{ContentType, HeaderName, HeaderValue},
    },
    transport::smtp::{
        Error,
        authentication::{Credentials, DEFAULT_MECHANISMS},
        client::{AsyncSmtpConnection, Certificate, Tls, TlsParameters},
        commands::{Data, Mail as From, Rcpt},
        extension::{ClientId, Extension, MailBodyParameter, MailParameter},
        response::Severity,
    },
};
use secrecy::ExposeSecret;
use tokio::time::{Instant, timeout, timeout_at};

use crate::SecretError;

/// The content was on its way or gone, and no answer came: the mail may have arrived.
pub const NO_ANSWER: &str = "smtp:no-answer";
const UNREACHABLE: &str = "smtp:unreachable";
const TLS: &str = "smtp:starttls";
/// For one mail, from the look-up of the name to the yes of the server.
const SEND: Duration = Duration::from_secs(30);
/// For one address of the server, so that a dead one leaves time for the next.
const CONNECT: Duration = Duration::from_secs(10);

#[async_trait]
pub trait Mailer: Send + Sync {
    async fn send(&self, mail: Mail) -> Result<(), MailError>;
}

#[derive(Clone, Debug)]
pub struct Mail {
    /// The part of the Message-ID before the `@`: the same in every try of one mail.
    pub id: String,
    pub to: Account,
    pub subject: String,
    pub text: String,
}

struct Smtp {
    host: String,
    port: u16,
    tls: Tls,
    credentials: Option<Credentials>,
    from: Mailbox,
    /// Of `from`, in ASCII: a Message-ID takes nothing else.
    domain: String,
}

/// `Err` names the key, never its value.
pub fn smtp_mailer(settings: &SmtpSettings) -> Result<Arc<dyn Mailer>, SecretError> {
    let refuse = |text: &str| SecretError::Config(text.to_owned());
    let from: Mailbox = settings.from.parse().map_err(|_| {
        refuse("smtp.from: must be an address, such as EMaigrator <noreply@example.com>")
    })?;
    // `[192.0.2.1]` is no name, and stays as it is.
    let domain = url::Host::parse(from.email.domain())
        .map_or_else(|_| from.email.domain().to_owned(), |name| name.to_string());
    // Empty is "not set", as in the environment.
    let name = settings.username.as_deref().filter(|name| !name.is_empty());
    let password = settings.password.as_ref().map(ExposeSecret::expose_secret);
    let credentials = match (name, password.filter(|password| !password.is_empty())) {
        (Some(name), Some(password)) => {
            Some(Credentials::new(name.to_owned(), password.to_owned()))
        }
        (None, None) => None,
        _ => {
            return Err(refuse(
                "smtp.username: needs smtp.password, and the other way round",
            ));
        }
    };
    let bad_file = || refuse("smtp.extra_ca_file: cannot be read as a file of certificates");
    let authorities = match &settings.extra_ca_file {
        Some(file) => {
            let pem = fs::read(file).map_err(|_| bad_file())?;
            Some(Certificate::from_pem(&pem).map_err(|_| bad_file())?)
        }
        None => None,
    };
    // Trusts what the computer trusts, and the authorities of the file.
    let parameters = || {
        let builder = TlsParameters::builder(settings.host.clone());
        match authorities {
            Some(more) => builder
                .add_root_certificate(more)
                .build()
                .map_err(|_| bad_file()),
            None => builder
                .build()
                .map_err(|_| refuse("smtp.tls: this computer cannot set it up")),
        }
    };
    let tls = match settings.tls {
        SmtpTls::None => Tls::None,
        // Never `Opportunistic`: a server without STARTTLS gets no mail and no password.
        SmtpTls::StartTls => Tls::Required(parameters()?),
        SmtpTls::Implicit => Tls::Wrapper(parameters()?),
    };
    Ok(Arc::new(Smtp {
        host: settings.host.clone(),
        port: settings.port,
        tls,
        credentials,
        from,
        domain,
    }))
}

impl Smtp {
    /// Not `AsyncSmtpTransport`: it waits for the answer to its goodbye without a limit, and a mail that the server
    /// took would count as not sent. It also does not tell a lost answer from a mail that never went out.
    async fn deliver(&self, message: &Message) -> Result<(), MailError> {
        let (end, content) = (Instant::now() + SEND, message.formatted());
        let late = |_| failed(UNREACHABLE);
        let mut connection = timeout_at(end, self.connect()).await.map_err(late)??;
        let sent = async {
            let ready = self.announce(&mut connection, message.envelope(), content.is_ascii());
            timeout_at(end, ready).await.map_err(late)??;
            // Nothing tells how much of the content went out before an error, so from here on it may have arrived.
            match timeout_at(end, connection.message(&content)).await {
                Ok(Ok(answer)) if answer.code().severity == Severity::PositiveCompletion => Ok(()),
                Ok(Err(error)) => Err(refused(&error, NO_ANSWER)),
                _ => Err(failed(NO_ANSWER)),
            }
        }
        .await;
        // Nothing of the goodbye counts.
        tokio::spawn(async move { timeout(CONNECT, connection.abort()).await });
        sent
    }

    async fn connect(&self) -> Result<AsyncSmtpConnection, MailError> {
        let (server, own) = ((self.host.as_str(), self.port), ClientId::default());
        let at_once = match &self.tls {
            Tls::Wrapper(parameters) => Some(parameters.clone()),
            _ => None,
        };
        let wrapped = at_once.is_some();
        let mut connection =
            AsyncSmtpConnection::connect_tokio1(server, Some(CONNECT), &own, at_once, None)
                .await
                .map_err(|error| {
                    let tls = wrapped && is_handshake(&error);
                    refused(&error, if tls { TLS } else { UNREACHABLE })
                })?;
        if let Tls::Required(parameters) = &self.tls {
            // An error when the server does not offer it.
            let secured = connection.starttls(parameters.clone(), &own).await;
            secured.map_err(|error| refused(&error, TLS))?;
        }
        Ok(connection)
    }

    /// All that comes before the content.
    async fn announce(
        &self,
        connection: &mut AsyncSmtpConnection,
        envelope: &Envelope,
        ascii: bool,
    ) -> Result<(), MailError> {
        if let Some(credentials) = &self.credentials {
            let signed_in = connection.auth(DEFAULT_MECHANISMS, credentials).await;
            signed_in.map_err(|error| refused(&error, "smtp:sign-in"))?;
        }
        let mut addresses = envelope.to().iter().chain(envelope.from());
        let mut parameters = Vec::new();
        // Letters outside of ASCII only go to a server that says it can take them.
        for (needed, extension, parameter) in [
            (
                !addresses.all(|address| AsRef::<str>::as_ref(address).is_ascii()),
                Extension::SmtpUtfEight,
                MailParameter::SmtpUtfEight,
            ),
            (
                !ascii,
                Extension::EightBitMime,
                MailParameter::Body(MailBodyParameter::EightBitMime),
            ),
        ] {
            if needed && !connection.server_info().supports_feature(extension) {
                return Err(failed(UNREACHABLE));
            }
            if needed {
                parameters.push(parameter);
            }
        }
        let refuse = |error| refused(&error, UNREACHABLE);
        let from = From::new(envelope.from().cloned(), parameters);
        connection.command(from).await.map_err(refuse)?;
        for to in envelope.to() {
            let to = Rcpt::new(to.clone(), vec![]);
            connection.command(to).await.map_err(refuse)?;
        }
        let answer = connection.command(Data).await.map_err(refuse)?;
        if answer.code().severity == Severity::PositiveIntermediate {
            Ok(())
        } else {
            Err(failed(UNREACHABLE))
        }
    }
}

/// `lettre` has one kind for all that fails before the first line, also a server that nobody reaches.
fn is_handshake(error: &Error) -> bool {
    use io::ErrorKind::{InvalidData, UnexpectedEof};
    let mut cause = error.source();
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<io::Error>() {
            return matches!(error.kind(), InvalidData | UnexpectedEof);
        }
        cause = error.source();
    }
    false
}

/// The status of the server, or `code` when it gave none.
fn refused(error: &Error, code: &str) -> MailError {
    let status = error.status().map(|status| format!("smtp:{status}"));
    failed(status.as_deref().unwrap_or(code))
}

/// Without the text of the error: it holds what the server said.
fn failed(code: &str) -> MailError {
    MailError {
        class: ErrorClass::Unavailable,
        code: ErrorCode::new(code),
    }
}

#[async_trait]
impl Mailer for Smtp {
    async fn send(&self, mail: Mail) -> Result<(), MailError> {
        let to: Result<Address, _> = mail.to.as_str().parse();
        // Or an absence note would answer it.
        let automatic = HeaderName::new_from_ascii_str("Auto-Submitted");
        let automatic = HeaderValue::new(automatic, "auto-generated".to_owned());
        let message = Message::builder()
            .from(self.from.clone())
            .to(to.map_err(|_| failed("smtp:bad-address"))?.into())
            .subject(mail.subject)
            .message_id(Some(format!("<{}@{}>", mail.id, self.domain)))
            .raw_header(automatic)
            .header(ContentType::TEXT_PLAIN)
            .body(mail.text)
            .map_err(|_| failed("smtp:bad-address"))?;
        self.deliver(&message).await
    }
}
