//! Migration domain types and rules. No I/O.

mod catalog;
mod connector;
mod error;
mod fixes;
mod folder;
mod identity;
mod limits;
mod message;
pub mod mime;
mod preflight;
mod settings;
mod state;
mod who;

pub use catalog::{ERROR_RULES, explain, while_waiting, whose};
pub use connector::{
    Attempt, DestEntry, ListItem, ListQuery, MailDestination, MailSource, Probe, SourceCaps,
    Window, WriteJournal, WriteRequest, Written,
};
pub use error::{ErrorClass, ErrorCode, ErrorRule, MailError, RemediationAction, Severity};
pub use fixes::{FolderFix, resolve_destinations};
pub use folder::{
    Folder, FolderPath, FolderRole, has_unseen, in_scope, known_role, standard_folder,
};
pub use identity::{
    IdentityFields, IdentityKey, MigrationKey, bracketed_message_id, hex, utc_seconds,
};
pub use limits::{Limits, destination_limits};
pub use message::{
    AttachmentMeta, Attachments, DestId, Flags, ItemKind, MessageMeta, Opened, Part, RawMessage,
    SourceRef,
};
pub use preflight::{
    Estimate, Issue, IssueType, Plan, ScannedFolder, ScannedMailbox, analyze, messages_per_minute,
};
pub use settings::{
    AiSettings, DatabaseSettings, EngineSettings, GraphImport, GraphSettings, ImapSettings,
    LimitSettings, RetentionSettings, SecretMode, SecretSettings, Settings, SettingsError,
    SmtpSettings, SmtpTls, TelemetrySettings,
};
pub use state::{Action, JobStatus, MailboxStatus, Mode, allowed_from};
pub use who::{Access, Account, AuthMethod, InvalidAccount, ProviderId, Side, TenantId};

/// The lower case of every comparison here: one character for one, so `Σ` never becomes `ς` and
/// `U+0130` stays.
pub fn lower(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut mapped = c.to_lowercase();
            match (mapped.next(), mapped.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}
