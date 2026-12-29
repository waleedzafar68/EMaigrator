//! What each destination refuses.

use crate::{FolderPath, FolderRole, IssueType, ProviderId, known_role, lower};

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_depth: Option<usize>,
    /// UTF-16 units of the joined path.
    pub max_path: Option<usize>,
    pub illegal: &'static [char],
    pub separator: char,
    pub max_message: Option<u64>,
    pub warn_message: Option<u64>,
    /// Checked on the first segment only (CORE-NEW-6).
    pub reserved: &'static [&'static str],
}

/// `reserved` leaves out the names that a connector maps to a standard folder: they are targets.
pub fn destination_limits(provider: ProviderId) -> Limits {
    match provider {
        ProviderId::Graph => Limits {
            max_depth: Some(300),
            max_path: Some(16_000),
            illegal: &['/', '\\', ':', '*', '?', '"', '<', '>', '|'],
            separator: '/',
            max_message: Some(150 * 1024 * 1024),
            // The default of a tenant. An admin can raise it to 150 MB (O-06).
            warn_message: Some(35_000_000),
            reserved: &["Archive", "Outbox"],
        },
        ProviderId::Imap => Limits {
            max_depth: None,
            max_path: None,
            illegal: &['/', '\0', '\r', '\n', '\t'],
            separator: '/',
            max_message: None,
            warn_message: None,
            reserved: &[],
        },
        ProviderId::Gmail => Limits {
            max_depth: None,
            max_path: Some(225),
            illegal: &['/'],
            separator: '/',
            max_message: Some(150 * 1024 * 1024),
            warn_message: None,
            reserved: &[
                "STARRED",
                "IMPORTANT",
                "UNREAD",
                "CHAT",
                "CATEGORY_PERSONAL",
                "CATEGORY_SOCIAL",
                "CATEGORY_PROMOTIONS",
                "CATEGORY_UPDATES",
                "CATEGORY_FORUMS",
            ],
        },
    }
}

impl Limits {
    /// `MessageTooLarge`, `MessageLarge` or nothing. The only place that compares a size with a limit.
    pub fn size_issue(&self, bytes: u64) -> Option<IssueType> {
        if self.max_message.is_some_and(|max| bytes > max) {
            Some(IssueType::MessageTooLarge)
        } else if self.warn_message.is_some_and(|max| bytes > max) {
            Some(IssueType::MessageLarge)
        } else {
            None
        }
    }

    /// Also in another language: a destination finds its own folder by the role of the name.
    pub(crate) fn is_reserved(&self, path: &FolderPath) -> bool {
        path.segments().first().is_some_and(|first| {
            let role = known_role(first);
            let first = lower(first.trim());
            self.reserved.iter().any(|name| {
                lower(name) == first || (role != FolderRole::None && known_role(name) == role)
            })
        })
    }

    pub(crate) fn path_length(&self, path: &FolderPath) -> usize {
        let names: usize = path
            .segments()
            .iter()
            .map(|name| name.encode_utf16().count())
            .sum();
        names + path.depth().saturating_sub(1) * self.separator.len_utf16()
    }
}
