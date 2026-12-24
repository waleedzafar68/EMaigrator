//! A connection as the user saved it.

use std::collections::BTreeMap;

use emaigrator_core::{Account, ProviderId};
use serde::{Deserialize, Serialize};

/// Checked connection, without a secret. Stored as JSON in `connections.settings`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ConnectionSpec {
    /// Host is fixed per region: `us-east-1`, `us-west-2`, `eu-west-1`.
    WorkMail {
        region: String,
        account: Option<Account>,
    },
    Imap {
        host: String,
        port: u16,
        tls: ImapTls,
        account: Option<Account>,
    },
    Graph {
        tenant_id: String,
        client_id: String,
        account: Option<Account>,
    },
    Gmail {
        account: Option<Account>,
    },
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImapTls {
    Implicit,
    StartTls,
}

pub type FieldErrors = BTreeMap<String, Vec<String>>;

impl ConnectionSpec {
    pub fn provider(&self) -> ProviderId {
        match self {
            Self::WorkMail { .. } | Self::Imap { .. } => ProviderId::Imap,
            Self::Graph { .. } => ProviderId::Graph,
            Self::Gmail { .. } => ProviderId::Gmail,
        }
    }

    pub fn default_account(&self) -> Option<&Account> {
        match self {
            Self::WorkMail { account, .. }
            | Self::Imap { account, .. }
            | Self::Graph { account, .. }
            | Self::Gmail { account } => account.as_ref(),
        }
    }
}
