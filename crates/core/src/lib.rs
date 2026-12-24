//! Migration domain types and rules. No I/O.

mod catalog;
mod error;
mod fixes;
mod folder;
mod identity;
mod limits;
mod message;
pub mod mime;
mod preflight;
mod who;

pub use catalog::{ERROR_RULES, explain};
pub use error::{ErrorClass, ErrorCode, ErrorRule, MailError, RemediationAction, Severity};
pub use fixes::{FolderFix, resolve_destinations};
pub use folder::{Folder, FolderPath, FolderRole, in_scope, known_role, standard_folder};
pub use identity::{IdentityFields, IdentityKey, MigrationKey, bracketed_message_id};
pub use limits::{Limits, destination_limits};
pub use message::{
    AttachmentMeta, Attachments, DestId, Flags, ItemKind, MessageMeta, Opened, Part, RawMessage,
    SourceRef, missing_attachments,
};
pub use preflight::{Estimate, Issue, IssueType, Plan, ScannedFolder, ScannedMailbox, analyze};
pub use who::{Access, Account, AuthMethod, InvalidAccount, ProviderId, Side, TenantId};

/// The lower case of every comparison here: one character for one, so `Σ` never becomes `ς` and
/// `U+0130` stays.
fn lower(text: &str) -> String {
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
