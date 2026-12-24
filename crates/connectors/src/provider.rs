//! What the product can do.

use emaigrator_core::{AuthMethod, ProviderId};
use serde::Serialize;

/// What the product can do. The API's `/providers` and the wizard read only this (O-11, G-63).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub struct ProviderInfo {
    pub id: ProviderId,
    pub can_be_source: bool,
    pub can_be_destination: bool,
    /// At least one sign-in method opens many mailboxes. For a saved connection ask `AuthMethod::one_secret_per_mailbox`.
    pub can_batch: bool,
    pub supported_auth: &'static [AuthMethod],
}

/// The first release moves mail from IMAP or `WorkMail` to Microsoft 365, and offers nothing else.
pub fn providers() -> &'static [ProviderInfo] {
    &[
        ProviderInfo {
            id: ProviderId::Imap,
            can_be_source: true,
            can_be_destination: false,
            can_batch: false,
            supported_auth: &[AuthMethod::ImapBasic],
        },
        ProviderInfo {
            id: ProviderId::Graph,
            can_be_source: false,
            can_be_destination: true,
            can_batch: true,
            supported_auth: &[AuthMethod::GraphAppOAuth],
        },
    ]
}
