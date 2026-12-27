//! Settings types, so that connectors, engine, server and binary share them. `emaigrator` loads them.

use std::{net::SocketAddr, path::PathBuf};

use secrecy::SecretString;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default = "d::listen")]
    pub listen: SocketAddr,
    /// After `load`: an origin such as `https://mail.example.com`, without a slash at the end.
    #[serde(default = "d::public_url")]
    pub public_url: String,
    /// Only way to run on plain http with a host other than localhost.
    #[serde(default)]
    pub allow_insecure_http: bool,
    /// CIDR blocks whose `X-Forwarded-For` is believed.
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    pub database: DatabaseSettings,
    /// Without it `key_wrapper` names what is missing, as for an empty one.
    #[serde(default)]
    pub secrets: SecretSettings,
    #[serde(default)]
    pub engine: EngineSettings,
    #[serde(default)]
    pub limits: LimitSettings,
    #[serde(default)]
    pub imap: ImapSettings,
    #[serde(default)]
    pub graph: GraphSettings,
    #[serde(default)]
    pub retention: RetentionSettings,
    #[serde(default)]
    pub smtp: Option<SmtpSettings>,
    #[serde(default)]
    pub telemetry: TelemetrySettings,
    /// Not set: the feature is off, and no button is shown.
    #[serde(default)]
    pub ai: Option<AiSettings>,
}
/// `url` and `model` belong together. `api_key` needs `https`, or a host that is `localhost` or a loopback address.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiSettings {
    pub url: String,
    pub model: String,
    pub api_key: Option<SecretString>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseSettings {
    pub url: SecretString,
    /// Wins over a password in `url`. Any character is allowed here (OPS-NEW-19).
    pub password: Option<SecretString>,
    /// At least 5: two listeners (`em_work`, `em_events`) keep one each for as long as the program runs.
    #[serde(default = "d::ten")]
    pub max_connections: u32,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
pub enum SecretMode {
    #[default]
    #[serde(alias = "localkey")]
    LocalKey,
    #[serde(alias = "azurekeyvault")]
    AzureKeyVault,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretSettings {
    #[serde(default)]
    pub mode: SecretMode,
    /// `LocalKey`: base64 of exactly 32 bytes. `AzureKeyVault`: not used.
    pub master_key: Option<SecretString>,
    /// Older keys that may still open envelopes, newest first.
    #[serde(default)]
    pub previous_keys: Vec<SecretString>,
    pub key_url: Option<String>,
}
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EngineSettings {
    pub max_mailboxes: usize,
    pub copies_per_mailbox: usize,
    pub memory_budget_mb: u64,
}
impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            max_mailboxes: 8,
            copies_per_mailbox: 1,
            memory_budget_mb: 512,
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LimitSettings {
    pub graph_requests_per_10_min: u32,
    pub graph_open_requests: u32,
    pub graph_upload_mb_per_5_min: u32,
    pub gmail_imports_per_second: u32,
    pub imap_connections: u32,
}
impl Default for LimitSettings {
    fn default() -> Self {
        Self {
            graph_requests_per_10_min: 10_000,
            graph_open_requests: 4,
            graph_upload_mb_per_5_min: 150,
            gmail_imports_per_second: 4,
            imap_connections: 2,
        }
    }
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ImapSettings {
    pub allowed_private_hosts: Vec<String>,
    pub allowed_ports: Vec<u16>,
    pub extra_ca_file: Option<PathBuf>,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GraphImport {
    #[default]
    Standard,
    BetaImportMime,
}
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GraphSettings {
    pub import_mode: GraphImport,
}
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RetentionSettings {
    pub log_days: u32,
    pub ledger_days: u32,
}
impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            log_days: 30,
            ledger_days: 90,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SmtpTls {
    #[default]
    StartTls,
    Implicit,
    None,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub tls: SmtpTls,
    pub username: Option<String>,
    pub password: Option<SecretString>,
    pub from: String,
    pub extra_ca_file: Option<PathBuf>,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TelemetrySettings {
    pub json_logs: bool,
    pub otlp_endpoint: Option<String>,
    pub metrics_listen: Option<SocketAddr>,
}

mod d {
    pub fn listen() -> std::net::SocketAddr {
        std::net::SocketAddr::from(([127, 0, 0, 1], 8080))
    }
    pub fn public_url() -> String {
        "http://localhost:8080".into()
    }
    pub fn ten() -> u32 {
        10
    }
}

#[derive(thiserror::Error, Debug)]
#[error("{key}: {problem}")]
pub struct SettingsError {
    pub key: String,
    pub problem: String,
}
