//! Migration domain types and rules. No I/O.

mod catalog;
mod error;
mod folder;
mod identity;
mod message;
mod who;

pub use catalog::{ERROR_RULES, explain};
pub use error::{ErrorClass, ErrorCode, ErrorRule, MailError, RemediationAction, Severity};
pub use folder::{Folder, FolderPath, FolderRole, in_scope, known_role};
pub use identity::{IdentityFields, IdentityKey, MigrationKey, bracketed_message_id};
pub use message::{
    AttachmentMeta, Attachments, DestId, Flags, ItemKind, MessageMeta, Opened, Part, RawMessage,
    SourceRef, missing_attachments,
};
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
