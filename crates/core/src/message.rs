//! One message as the engine sees it, and the attachment comparison.

use std::{collections::HashMap, fmt};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{IdentityKey, lower};

/// Opaque, stable across sessions, at most 1,024 bytes (MAIL-S11). IMAP: `<uidvalidity>:<uid>`.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct SourceRef(pub String);
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct DestId(pub String);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Flags {
    pub seen: bool,
    pub answered: bool,
    pub flagged: bool,
    pub draft: bool,
    pub deleted: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemKind {
    Mail,
    Calendar,
    Contact,
    Other,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AttachmentMeta {
    pub name: Option<String>,
    pub content_type: Option<String>,
    pub size: Option<u64>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Attachments {
    Unknown,
    Known(Vec<AttachmentMeta>),
}

/// Has no body field, on purpose (CORE-17).
/// `Debug` leaves out identity, message id, subject, labels and attachments: people write them, and `WriteRequest` prints this type.
#[derive(Clone, PartialEq, Eq)]
pub struct MessageMeta {
    pub at: SourceRef,
    pub identity: IdentityKey,
    pub message_id: Option<String>,
    pub received_at: Option<OffsetDateTime>,
    pub subject: Option<String>,
    pub flags: Flags,
    pub labels: Vec<String>,
    pub size: Option<u64>,
    pub attachments: Attachments,
    pub kind: ItemKind,
}
impl fmt::Debug for MessageMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageMeta")
            .field("at", &self.at)
            .field("received_at", &self.received_at)
            .field("flags", &self.flags)
            .field("size", &self.size)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// RFC 822 bytes as the server sent them. Lives in memory only. `Debug` prints the length.
#[derive(Clone)]
pub struct RawMessage(pub Bytes);
impl fmt::Debug for RawMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RawMessage({} bytes)", self.0.len())
    }
}

/// One source message as `open` gives it. The ledger holds no flags and no labels, so they come with the body (R-35).
#[derive(Clone, Debug)]
pub struct Opened {
    pub raw: RawMessage,
    pub flags: Flags,
    pub labels: Vec<String>,
}

/// One attachment cut out of a large message, or missing at the destination.
#[derive(Clone)]
pub struct Part {
    pub name: String,
    pub content_type: String,
    pub content_id: Option<String>,
    pub inline: bool,
    pub bytes: Bytes,
}

/// What makes two attachments the same one: trimmed lowercase name + NUL + content type.
pub(crate) fn attachment_key(meta: &AttachmentMeta) -> String {
    let part = |text: &Option<String>| lower(text.as_deref().unwrap_or_default().trim());
    format!("{}\0{}", part(&meta.name), part(&meta.content_type))
}

/// Multiset difference by trimmed lowercase name + NUL + content type. Source order kept (CORE-18).
pub fn missing_attachments(
    source: &[AttachmentMeta],
    dest: &[AttachmentMeta],
) -> Vec<AttachmentMeta> {
    let mut there: HashMap<String, usize> = HashMap::new();
    for meta in dest {
        *there.entry(attachment_key(meta)).or_default() += 1;
    }
    source
        .iter()
        .filter(|meta| match there.get_mut(&attachment_key(meta)) {
            Some(left) if *left > 0 => {
                *left -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}
