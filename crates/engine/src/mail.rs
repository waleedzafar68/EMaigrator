//! The mail that tells a user about the end of a run, and the way to the mail server.

use std::{fs, sync::Arc, time::Duration};

use async_trait::async_trait;
use emaigrator_core::{Account, ErrorClass, ErrorCode, MailError, SmtpSettings, SmtpTls};
use lettre::{
    Address, Message,
    message::{Mailbox, header::ContentType},
    transport::smtp::{
        Error,
        authentication::{Credentials, DEFAULT_MECHANISMS},
        client::{AsyncSmtpConnection, Certificate, Tls, TlsParameters},
        extension::ClientId,
    },
};
use secrecy::ExposeSecret;
use tokio::time::timeout;

use crate::SecretError;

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
}

/// `Err` names the key, never its value.
pub fn smtp_mailer(settings: &SmtpSettings) -> Result<Arc<dyn Mailer>, SecretError> {
    let refuse = |text: &str| SecretError::Config(text.to_owned());
    let from = settings.from.parse().map_err(|_| {
        refuse("smtp.from: must be an address, such as EMaigrator <noreply@example.com>")
    })?;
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
    }))
}

impl Smtp {
    /// Not `AsyncSmtpTransport`: it waits for the answer to its goodbye without a limit, and a mail that the server
    /// took would count as not sent.
    async fn deliver(&self, message: &Message) -> Result<(), Error> {
        let (server, own) = ((self.host.as_str(), self.port), ClientId::default());
        let at_once = match &self.tls {
            Tls::Wrapper(parameters) => Some(parameters.clone()),
            _ => None,
        };
        let mut connection =
            AsyncSmtpConnection::connect_tokio1(server, Some(CONNECT), &own, at_once, None).await?;
        if let Tls::Required(parameters) = &self.tls {
            // An error when the server does not offer it.
            connection.starttls(parameters.clone(), &own).await?;
        }
        if let Some(credentials) = &self.credentials {
            connection.auth(DEFAULT_MECHANISMS, credentials).await?;
        }
        connection
            .send(message.envelope(), &message.formatted())
            .await?;
        // The mail is taken, whatever comes now.
        tokio::spawn(async move { timeout(CONNECT, connection.abort()).await });
        Ok(())
    }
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
        let message = Message::builder()
            .from(self.from.clone())
            .to(to.map_err(|_| failed("smtp:bad-address"))?.into())
            .subject(mail.subject)
            .message_id(None)
            .header(ContentType::TEXT_PLAIN)
            .body(mail.text)
            .map_err(|_| failed("smtp:bad-address"))?;
        match timeout(SEND, self.deliver(&message)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(error.status().map_or_else(
                || failed("smtp:unreachable"),
                |status| failed(&format!("smtp:{status}")),
            )),
            Err(_) => Err(failed("smtp:unreachable")),
        }
    }
}
