//! A connection as the user saved it.

use std::{collections::BTreeMap, net::IpAddr};

use emaigrator_core::{Account, AuthMethod, ProviderId};
use serde::{Deserialize, Serialize};

use crate::providers;

/// The only `WorkMail` regions.
const REGIONS: [&str; 3] = ["us-east-1", "us-west-2", "eu-west-1"];
const KEYS: [&str; 8] = [
    "preset",
    "region",
    "host",
    "port",
    "security",
    "tenantId",
    "clientId",
    "accountEmail",
];

/// Checked connection, without a secret. Stored as JSON in `connections.settings`.
/// Only `parse` makes one from outside input: `Deserialize` is for what the database gives back.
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

fn add(errors: &mut FieldErrors, key: &str, problem: impl Into<String>) {
    errors
        .entry(key.to_owned())
        .or_default()
        .push(problem.into());
}

/// A blank value counts as missing.
fn value<'a>(settings: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    let text = settings.get(key).map(|text| text.trim());
    text.filter(|text| !text.is_empty())
}

fn required<'a>(
    settings: &'a BTreeMap<String, String>,
    key: &str,
    errors: &mut FieldErrors,
) -> Option<&'a str> {
    let found = value(settings, key);
    if found.is_none() {
        add(errors, key, format!("Missing required setting '{key}'."));
    }
    found
}

fn region_of(text: &str) -> Option<&'static str> {
    REGIONS
        .into_iter()
        .find(|region| region.eq_ignore_ascii_case(text))
}

/// The region whose `WorkMail` host this is.
fn workmail_host(host: &str) -> Option<&'static str> {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let region = host
        .strip_prefix("imap.mail.")?
        .strip_suffix(".awsapps.com")?;
    region_of(region)
}

fn is_under_workmail(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    host.ends_with(".awsapps.com")
}

/// An IPv6 address may stand in brackets.
pub(crate) fn unbracketed(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

/// An IP address, or a host name in ASCII. A name in other letters has its `xn--` form.
fn is_host(host: &str) -> bool {
    if unbracketed(host).parse::<IpAddr>().is_ok() {
        return true;
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    let label = |label: &str| {
        let mut bytes = label.bytes();
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    // System resolvers read `127.1` and `0x7f000001` as addresses.
    let number = |last: &str| {
        last.bytes().all(|b| b.is_ascii_digit()) || last.to_ascii_lowercase().starts_with("0x")
    };
    name.len() <= 253 && name.split('.').all(label) && !name.rsplit('.').next().is_some_and(number)
}

/// A preset fixes host, port and TLS. A `WorkMail` host that is sent without the preset gets it too,
/// so that the region and the host always agree.
fn imap(
    settings: &BTreeMap<String, String>,
    account: Option<Account>,
    errors: &mut FieldErrors,
) -> Option<ConnectionSpec> {
    let preset = value(settings, "preset");
    let preset = preset.is_some_and(|preset| preset.eq_ignore_ascii_case("workmail"));
    let asked = value(settings, "region");
    let host = value(settings, "host");
    let named = host.and_then(workmail_host).filter(|_| !preset);
    if preset || named.is_some() {
        let region = asked.map_or(named, region_of);
        match (asked, region) {
            (None, None) => add(
                errors,
                "region",
                "WorkMail preset requires a 'region' setting.",
            ),
            (Some(asked), None) => {
                let known = REGIONS.join(", ");
                // Only what looks like a region is repeated.
                let letters = asked
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-');
                let shown = if asked.len() <= 40 && letters {
                    format!(" '{asked}'")
                } else {
                    String::new()
                };
                let problem =
                    format!("Unknown WorkMail region{shown}. Supported regions: {known}.");
                add(errors, "region", problem);
            }
            _ if named.is_some() && region != named => {
                add(errors, "region", "The region does not match the host.");
            }
            _ => {}
        }
        let region = region?.to_owned();
        return Some(ConnectionSpec::WorkMail { region, account });
    }

    if host.is_none() {
        add(
            errors,
            "host",
            "Custom IMAP server requires a 'host' setting.",
        );
    } else if host.is_some_and(is_under_workmail) {
        let known = REGIONS.join(", ");
        let problem = format!("Not a WorkMail host. Supported regions: {known}.");
        add(errors, "host", problem);
    } else if !host.is_some_and(is_host) {
        add(errors, "host", "Not a host name or an IP address.");
    }
    let tls = match value(settings, "security").map(str::to_ascii_lowercase) {
        None => ImapTls::Implicit,
        Some(text) if text == "implicit" => ImapTls::Implicit,
        Some(text) if text == "starttls" => ImapTls::StartTls,
        Some(_) => {
            add(errors, "security", "Use 'implicit' or 'starttls'.");
            ImapTls::Implicit
        }
    };
    let port = match value(settings, "port") {
        None if tls == ImapTls::StartTls => Some(143),
        None => Some(993),
        // A number would also be read with a `+` in front.
        Some(text) => text
            .parse()
            .ok()
            .filter(|port| *port > 0 && !text.starts_with('+')),
    };
    if port.is_none() {
        add(errors, "port", "Use a number from 1 to 65535.");
    }
    Some(ConnectionSpec::Imap {
        host: host?.to_owned(),
        port: port?,
        tls,
        account,
    })
}

fn is_guid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// A GUID or a domain name. It becomes a part of the path of the token address, so nothing else.
fn is_tenant(text: &str) -> bool {
    let label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    is_guid(text) || text.len() <= 253 && text.contains('.') && text.split('.').all(label)
}

fn graph(
    settings: &BTreeMap<String, String>,
    account: Option<Account>,
    errors: &mut FieldErrors,
) -> Option<ConnectionSpec> {
    let tenant = required(settings, "tenantId", errors);
    if tenant.is_some_and(|tenant| !is_tenant(tenant)) {
        add(
            errors,
            "tenantId",
            "Use the tenant id (a GUID) or a domain name.",
        );
    }
    let client = required(settings, "clientId", errors);
    if client.is_some_and(|client| !is_guid(client)) {
        add(
            errors,
            "clientId",
            "Use the application (client) id, a GUID.",
        );
    }
    Some(ConnectionSpec::Graph {
        tenant_id: tenant?.to_owned(),
        client_id: client?.to_owned(),
        account,
    })
}

impl ConnectionSpec {
    /// The only parser of the settings map. The API and the command line both call it.
    /// Keys: `preset` (`workmail` or `custom`), `region`, `host`, `port`, `security`, `tenantId`,
    /// `clientId`, `accountEmail`. An unknown key is an error.
    ///
    /// All wrong fields come back at once. No message repeats the value of an unknown key: it can
    /// be a password that was put there by mistake.
    pub fn parse(
        provider: ProviderId,
        auth: AuthMethod,
        settings: &BTreeMap<String, String>,
    ) -> Result<Self, FieldErrors> {
        let mut errors = FieldErrors::new();
        for key in settings.keys() {
            if !KEYS.contains(&key.as_str()) {
                add(&mut errors, key, "Unknown setting.");
            }
        }
        let account = value(settings, "accountEmail").and_then(|text| {
            let account = Account::parse(text);
            if account.is_err() {
                add(&mut errors, "accountEmail", "Not a mailbox address.");
            }
            account.ok()
        });
        let offered = providers().iter().find(|info| info.id == provider);
        if offered.is_some_and(|info| !info.supported_auth.contains(&auth)) {
            let problem = format!("The sign-in method {auth:?} is not supported here.");
            add(&mut errors, "auth", problem);
        }
        let spec = match (offered, provider) {
            (Some(_), ProviderId::Imap) => imap(settings, account, &mut errors),
            (Some(_), ProviderId::Graph) => graph(settings, account, &mut errors),
            _ => {
                add(
                    &mut errors,
                    "provider",
                    "This provider is not supported yet.",
                );
                None
            }
        };
        match spec {
            Some(spec) if errors.is_empty() => Ok(spec),
            _ => Err(errors),
        }
    }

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
