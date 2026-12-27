//! Who a row, a mailbox or a sign-in belongs to.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::{NonNilUuid, Uuid};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TenantId(NonNilUuid);
impl TenantId {
    /// `None` for the nil UUID. There is no other way to build one (G-80).
    pub fn new(id: Uuid) -> Option<Self> {
        NonNilUuid::new(id).map(Self)
    }
    pub fn get(self) -> Uuid {
        self.0.get()
    }
}

/// First argument of every store function that reads or changes tenant data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    System,
    Tenant(TenantId),
}

/// A mailbox address. `Debug` prints `<account>`; only `as_str` shows it (G-88).
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Account(String);
impl Account {
    /// Trims. Exactly one `@`, both sides filled, no space or control character, at most 320 bytes.
    pub fn parse(text: &str) -> Result<Self, InvalidAccount> {
        let text = text.trim();
        let filled_around_one_at = text.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        });
        if !filled_around_one_at
            || text.len() > 320
            || text.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(InvalidAccount);
        }
        Ok(Self(text.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<account>")
    }
}
impl TryFrom<String> for Account {
    type Error = InvalidAccount;
    fn try_from(s: String) -> Result<Self, InvalidAccount> {
        Self::parse(&s)
    }
}
impl From<Account> for String {
    fn from(a: Account) -> Self {
        a.0
    }
}
#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
#[error("not a mailbox address")]
pub struct InvalidAccount;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Imap,
    Graph,
    Gmail,
}
impl ProviderId {
    /// For people. `is_work_mail`: the connection is of that kind, which is IMAP too.
    pub fn label(self, is_work_mail: bool) -> &'static str {
        match self {
            Self::Imap if is_work_mail => "WorkMail",
            Self::Imap => "IMAP",
            Self::Graph => "Microsoft 365",
            Self::Gmail => "Google",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AuthMethod {
    ImapBasic,
    GraphAppOAuth,
    GmailServiceAccountDwd,
    WorkMailImpersonation,
}
impl AuthMethod {
    /// `true`: each mailbox needs its own secret. `false`: the secret of the connection opens them all (R-36).
    pub fn one_secret_per_mailbox(self) -> bool {
        matches!(self, Self::ImapBasic)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema), schema(as = ConnectionSide))]
#[serde(rename_all = "lowercase")]
pub enum Side {
    From,
    To,
}
