//! The shipped factory.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use emaigrator_core::{
    ErrorClass, ErrorCode, GraphImport, GraphSettings, ImapSettings, LimitSettings,
    MailDestination, MailError, MailSource, Probe, ProviderId, Side,
};
use tokio::time::{Instant, timeout};

use crate::{
    BaseUrls, ConnectionSpec, ConnectorFactory, Endpoint, Pacer, Rates, StartError, Waits,
    gmail::{GmailDestination, GmailSource, Session},
    graph::{GraphMailbox, Tokens},
    http::Http,
    imap::{self, ImapDestination, ImapSource},
    spec::unbracketed,
};

/// One request to Microsoft 365 or to a sign-in server with its whole answer. For a request to
/// Gmail, and for a whole message of Microsoft 365, it is the time without a byte, see `gmail::WHOLE`.
const REQUEST: Duration = Duration::from_secs(120);
/// A test of a connection answers within this.
const TEST: Duration = Duration::from_secs(60);
/// And it stops counting after this: a mailbox with thousands of folders must pass, or its owner
/// can never start.
const COUNTING: Duration = Duration::from_secs(20);
/// Microsoft 365 needs a request for each folder that has folders. A test stops reading them after
/// this, so that the write check still fits.
const WALK: Duration = Duration::from_secs(40);

/// The shipped factory. Owns one HTTP client, one token cache and one pacer per mailbox and server.
pub struct Connectors {
    imap: ImapSettings,
    limits: LimitSettings,
    urls: BaseUrls,
    waits: Waits,
    http: Arc<Http>,
    tokens: Arc<Tokens>,
    // shortcut: a pacer stays until the program ends; remove idle ones when a server sees very many mailboxes.
    pacers: Mutex<HashMap<Key, Arc<Pacer>>>,
    /// The IMAP mailboxes that are open for writing.
    written: Mutex<HashMap<Key, Weak<ImapSource>>>,
    /// What the open destinations of a Gmail mailbox know.
    sessions: Mutex<HashMap<Key, Weak<Session>>>,
}

impl Connectors {
    /// Refuses what would only fail later, at the first mailbox.
    pub fn new(
        imap: ImapSettings,
        graph: GraphSettings,
        limits: LimitSettings,
        urls: BaseUrls,
    ) -> Result<Arc<Self>, StartError> {
        Self::with_waits(imap, graph, limits, urls, Waits::default())
    }

    /// `waits` replaces the waits of a listing in the tests.
    pub fn with_waits(
        imap: ImapSettings,
        graph: GraphSettings,
        limits: LimitSettings,
        urls: BaseUrls,
        waits: Waits,
    ) -> Result<Arc<Self>, StartError> {
        if graph.import_mode != GraphImport::Standard {
            let problem = "graph.import_mode: beta-import-mime is not supported yet";
            return Err(StartError(problem.to_owned()));
        }
        if imap::trust(imap.extra_ca_file.as_deref()).is_err() {
            let problem = "imap.extra_ca_file: cannot be read as a file of certificates";
            return Err(StartError(problem.to_owned()));
        }
        let http = Http::new(&urls, REQUEST)?;
        let tokens = Tokens::new(Arc::clone(&http), urls.graph_login.clone());
        Ok(Arc::new(Self {
            imap,
            limits,
            urls,
            waits,
            http,
            tokens,
            pacers: Mutex::default(),
            written: Mutex::default(),
            sessions: Mutex::default(),
        }))
    }

    fn pacer(&self, at: &Endpoint, rates: Rates) -> Arc<Pacer> {
        let mut pacers = self.pacers.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(pacers.entry(key(at)).or_insert_with(|| Pacer::new(rates)))
    }

    async fn open(&self, at: &Endpoint, limits: imap::Limits) -> Result<ImapSource, MailError> {
        let pacer = self.pacer(at, Rates::imap(&self.limits));
        imap::mailbox(at, &self.imap, pacer, limits).await
    }

    /// Two destinations of one mailbox share one session: a check opens its mailbox a second time, and
    /// with one connection allowed that would wait for ever.
    async fn open_to_write(&self, at: &Endpoint) -> Result<ImapDestination, MailError> {
        let written = || self.written.lock().unwrap_or_else(PoisonError::into_inner);
        let is_open = |mailbox: &Arc<ImapSource>| mailbox.has_password(&at.credential.secret);
        let there = written().get(&key(at)).and_then(Weak::upgrade);
        if let Some(there) = there.filter(is_open) {
            return Ok(ImapDestination::new(there));
        }
        let mailbox = Arc::new(self.open(at, imap::Limits::default()).await?);
        let mut written = written();
        written.retain(|_, mailbox| mailbox.strong_count() > 0);
        written.insert(key(at), Arc::downgrade(&mailbox));
        Ok(ImapDestination::new(mailbox))
    }

    /// `left`: the folder of the test would stay if it ended now.
    async fn test(&self, side: Side, at: &Endpoint, left: &AtomicBool) -> Result<Probe, MailError> {
        // `all`: no folder can be missing from the list.
        let (folders, all) = match (side, at.spec.provider()) {
            // It counts without a look at the messages. The sign-in fails without the rights of this side.
            (side, ProviderId::Gmail) => return self.gmail(at, side).await?.probe().await,
            (Side::From, ProviderId::Graph) => {
                let mailbox = self.graph(at)?;
                let (mut folders, all) = mailbox.folders_until(Instant::now() + WALK).await?;
                folders.retain(|folder| !folder.hidden);
                (folders, all)
            }
            (side, ProviderId::Imap) => {
                let limits = imap::Limits {
                    counting: Some(COUNTING),
                    ..imap::Limits::default()
                };
                let mailbox = Arc::new(self.open(at, limits).await?);
                let mut folders = mailbox.list_folders().await?;
                folders.retain(|folder| !folder.hidden);
                if side == Side::To {
                    ImapDestination::new(mailbox).may_write(left).await?;
                }
                (folders, true)
            }
            (Side::To, ProviderId::Graph) => {
                let mailbox = self.graph(at)?;
                let (folders, all) = mailbox.folders_until(Instant::now() + WALK).await?;
                mailbox.may_write(all.then_some(folders.as_slice())).await?;
                (folders, all)
            }
        };
        // Unknown as soon as one folder with mail gave no count: a smaller total would be wrong.
        let with_mail = folders.iter().filter(|folder| folder.selectable);
        let messages = with_mail.map(|folder| folder.count).sum::<Option<u64>>();
        Ok(Probe {
            folders: folders.len() as u64,
            messages: messages.filter(|_| all),
        })
    }

    async fn gmail(&self, at: &Endpoint, side: Side) -> Result<GmailSource, MailError> {
        let pacer = self.pacer(at, Rates::gmail(&self.limits));
        let http = Arc::clone(&self.http);
        let mut mailbox = GmailSource::open(http, pacer, &self.urls, at, side).await?;
        mailbox.waits = self.waits;
        Ok(mailbox)
    }

    async fn gmail_to_write(&self, at: &Endpoint) -> Result<GmailDestination, MailError> {
        let mailbox = self.gmail(at, Side::To).await?;
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let session = sessions.get(&key(at)).and_then(Weak::upgrade);
        let session = session.unwrap_or_default();
        sessions.retain(|_, session| session.strong_count() > 0);
        sessions.insert(key(at), Arc::downgrade(&session));
        Ok(GmailDestination::new(mailbox, session))
    }

    fn graph(&self, at: &Endpoint) -> Result<GraphMailbox, MailError> {
        if at.spec.provider() != ProviderId::Graph {
            return Err(unfit(at));
        }
        let pacer = self.pacer(at, Rates::graph(&self.limits));
        let (http, tokens) = (Arc::clone(&self.http), Arc::clone(&self.tokens));
        let mut mailbox = GraphMailbox::new(http, tokens, pacer, &self.urls, at)?;
        mailbox.waits = self.waits;
        Ok(mailbox)
    }
}

/// Which mailbox at which server: the same address at another server is another mailbox.
type Key = (ProviderId, String, String);

fn key(at: &Endpoint) -> Key {
    let server = match &at.spec {
        ConnectionSpec::Graph { client_id, .. } => client_id.to_ascii_lowercase(),
        spec => imap::server(spec).map_or_else(String::new, |server| {
            let host = server.host.strip_suffix('.').unwrap_or(&server.host);
            // One address has many spellings.
            let host = unbracketed(host)
                .parse::<IpAddr>()
                .map_or_else(|_| host.to_ascii_lowercase(), |address| address.to_string());
            format!("{host}:{}", server.port)
        }),
    };
    let mailbox = at.mailbox.as_str().to_ascii_lowercase();
    (at.spec.provider(), server, mailbox)
}

/// `<provider>:<what>`.
fn error(at: &Endpoint, class: ErrorClass, what: &str) -> MailError {
    let provider = match at.spec.provider() {
        ProviderId::Imap => "imap",
        ProviderId::Graph => "graph",
        ProviderId::Gmail => "gmail",
    };
    MailError {
        class,
        code: ErrorCode::new(&format!("{provider}:{what}")),
    }
}

/// The provider cannot serve this side.
fn unfit(at: &Endpoint) -> MailError {
    error(at, ErrorClass::Fatal, "config")
}

#[async_trait]
impl ConnectorFactory for Connectors {
    async fn source(&self, at: &Endpoint) -> Result<Box<dyn MailSource>, MailError> {
        match at.spec.provider() {
            ProviderId::Gmail => Ok(Box::new(self.gmail(at, Side::From).await?)),
            ProviderId::Graph => Ok(Box::new(self.graph(at)?)),
            ProviderId::Imap => Ok(Box::new(self.open(at, imap::Limits::default()).await?)),
        }
    }

    async fn destination(&self, at: &Endpoint) -> Result<Box<dyn MailDestination>, MailError> {
        match at.spec.provider() {
            ProviderId::Imap => Ok(Box::new(self.open_to_write(at).await?)),
            ProviderId::Graph => Ok(Box::new(self.graph(at)?)),
            ProviderId::Gmail => Ok(Box::new(self.gmail_to_write(at).await?)),
        }
    }

    async fn probe(&self, side: Side, at: &Endpoint) -> Result<Probe, MailError> {
        let left = AtomicBool::new(false);
        let late = |_| {
            let class = ErrorClass::Transient { retry_after: None };
            Err(if left.load(Ordering::Relaxed) {
                error(at, ErrorClass::Fatal, "test-folder-left")
            } else {
                error(at, class, "timeout")
            })
        };
        timeout(TEST, self.test(side, at, &left))
            .await
            .unwrap_or_else(late)
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{Account, AuthMethod};

    use super::*;
    use crate::{ConnectionSpec, Credential, ImapTls};

    fn at(spec: ConnectionSpec, mailbox: &str) -> Endpoint {
        Endpoint {
            spec,
            credential: Credential {
                auth: AuthMethod::ImapBasic,
                secret: "s".to_owned().into(),
            },
            mailbox: Account::parse(mailbox).unwrap(),
        }
    }

    fn imap(host: &str, port: u16) -> ConnectionSpec {
        ConnectionSpec::Imap {
            host: host.into(),
            port,
            tls: ImapTls::Implicit,
            account: None,
        }
    }

    fn graph(client_id: &str) -> ConnectionSpec {
        ConnectionSpec::Graph {
            tenant_id: "contoso.com".into(),
            client_id: client_id.into(),
            account: None,
        }
    }

    #[test]
    fn workmail_is_reached_with_tls_from_the_first_byte_in_every_region() {
        for region in ["us-east-1", "us-west-2", "eu-west-1"] {
            let spec = ConnectionSpec::WorkMail {
                region: region.into(),
                account: None,
            };
            let server = crate::imap::server(&spec).unwrap();
            assert_eq!(server.host, format!("imap.mail.{region}.awsapps.com"));
            assert_eq!((server.port, server.tls), (993, ImapTls::Implicit));
        }
    }

    #[test]
    fn a_pacer_belongs_to_one_mailbox_at_one_server() {
        let user = "user@example.com";
        let workmail = ConnectionSpec::WorkMail {
            region: "eu-west-1".into(),
            account: None,
        };
        let host = "imap.mail.eu-west-1.awsapps.com";
        for (one, other) in [
            (at(workmail, user), at(imap(host, 993), "User@Example.COM")),
            (
                at(imap("Mail.Example.org.", 993), user),
                at(imap("mail.example.org", 993), user),
            ),
            (at(graph("ab-1"), user), at(graph("AB-1"), user)),
            // One address, however it is written.
            (
                at(imap("[2606:4700::1111]", 993), user),
                at(imap("2606:4700:0:0:0:0:0:1111", 993), user),
            ),
            (
                at(imap("93.184.216.34", 993), user),
                at(imap("[93.184.216.34]", 993), user),
            ),
        ] {
            assert_eq!(key(&one), key(&other));
        }
        for (one, other) in [
            (at(imap(host, 993), user), at(imap(host, 143), user)),
            (
                at(imap("a.example", 993), user),
                at(imap("b.example", 993), user),
            ),
            (at(graph("one"), user), at(graph("two"), user)),
            // Two addresses: only the case of A to Z folds.
            (
                at(imap(host, 993), "\u{c9}@example.com"),
                at(imap(host, 993), "\u{e9}@example.com"),
            ),
        ] {
            assert_ne!(key(&one), key(&other));
        }
    }
}
