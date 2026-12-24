//! The shipped factory.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use emaigrator_core::{
    ErrorClass, ErrorCode, GraphImport, GraphSettings, ImapSettings, LimitSettings,
    MailDestination, MailError, MailSource, Probe, ProviderId, Side,
};

use crate::{
    BaseUrls, ConnectorFactory, Endpoint, Pacer, Rates, StartError,
    graph::{GraphMailbox, Tokens},
    http::Http,
    imap,
};

/// One request to Microsoft 365 with its whole answer.
const REQUEST: Duration = Duration::from_secs(120);

/// The shipped factory. Owns one HTTP client, one token cache and one pacer per (provider, mailbox).
pub struct Connectors {
    imap: ImapSettings,
    limits: LimitSettings,
    urls: BaseUrls,
    http: Arc<Http>,
    tokens: Arc<Tokens>,
    // shortcut: a pacer stays until the program ends; remove idle ones when a server sees very many mailboxes.
    pacers: Mutex<HashMap<(ProviderId, String), Arc<Pacer>>>,
}

impl Connectors {
    /// Refuses what would only fail later, at the first mailbox.
    pub fn new(
        imap: ImapSettings,
        graph: GraphSettings,
        limits: LimitSettings,
        urls: BaseUrls,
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
            http,
            tokens,
            pacers: Mutex::default(),
        }))
    }

    /// One for each mailbox, however its address is written.
    fn pacer(&self, at: &Endpoint, rates: Rates) -> Arc<Pacer> {
        let key = (at.spec.provider(), at.mailbox.as_str().to_lowercase());
        let mut pacers = self.pacers.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(pacers.entry(key).or_insert_with(|| Pacer::new(rates)))
    }

    fn graph(&self, at: &Endpoint) -> Result<GraphMailbox, MailError> {
        if at.spec.provider() != ProviderId::Graph {
            return Err(unfit(at));
        }
        let pacer = self.pacer(at, Rates::graph(&self.limits));
        let (http, tokens) = (Arc::clone(&self.http), Arc::clone(&self.tokens));
        GraphMailbox::new(http, tokens, pacer, &self.urls, at)
    }
}

/// The provider cannot serve this side.
fn unfit(at: &Endpoint) -> MailError {
    let code = match at.spec.provider() {
        ProviderId::Imap => "imap:config",
        ProviderId::Graph => "graph:config",
        ProviderId::Gmail => "gmail:config",
    };
    MailError {
        class: ErrorClass::Fatal,
        code: ErrorCode::new(code),
    }
}

#[async_trait]
impl ConnectorFactory for Connectors {
    async fn source(&self, at: &Endpoint) -> Result<Box<dyn MailSource>, MailError> {
        if at.spec.provider() != ProviderId::Imap {
            return Err(unfit(at));
        }
        let pacer = self.pacer(at, Rates::imap(&self.limits));
        imap::open(at, &self.imap, pacer).await
    }

    async fn destination(&self, at: &Endpoint) -> Result<Box<dyn MailDestination>, MailError> {
        Ok(Box::new(self.graph(at)?))
    }

    async fn probe(&self, side: Side, at: &Endpoint) -> Result<Probe, MailError> {
        let folders = match side {
            Side::From => self.source(at).await?.list_folders().await?,
            Side::To => {
                let mailbox = self.graph(at)?;
                let folders = mailbox.list_folders().await?;
                mailbox.may_write().await?;
                folders
            }
        };
        // Unknown as soon as one folder with mail gave no count: a smaller total would be wrong.
        let with_mail = folders.iter().filter(|folder| folder.selectable);
        Ok(Probe {
            folders: folders.len() as u64,
            messages: with_mail.map(|folder| folder.count).sum(),
        })
    }
}
