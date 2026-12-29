use std::{fmt, time::Duration};

use serde::{Deserialize, Serialize};

use crate::Side;

/// `provider:detail` or `provider:status:detail`. Only `A-Z a-z 0-9 : _ . -`, at most 96 bytes.
/// Never holds server text, an address or a secret, so it may be stored, logged and shown.
/// No `Deserialize`: `new` is the only way in, also for a code read from the database.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub struct ErrorCode(String);

impl ErrorCode {
    /// Any other character becomes `_`; the rest is cut.
    pub fn new(text: &str) -> Self {
        // Characters, not bytes. The result is ASCII.
        Self(
            text.chars()
                .take(MOST)
                .map(|c| {
                    if c.is_ascii_alphanumeric() || ":_.-".contains(c) {
                        c
                    } else {
                        '_'
                    }
                })
                .collect(),
        )
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The same error, with a word at the end that says which mailbox of a pair it is of. For a job whose two sides have one
    /// provider: its codes do not tell.
    #[must_use]
    pub fn of(&self, side: Side) -> Self {
        let end = match side {
            Side::From => OF_OLD,
            Side::To => OF_NEW,
        };
        Self::new(&format!("{:.*}{end}", MOST - end.len(), self.0))
    }

    /// The code without that word, and the side that it named.
    pub fn side(&self) -> (&str, Option<Side>) {
        let ends = [(OF_OLD, Side::From), (OF_NEW, Side::To)];
        let found = ends
            .iter()
            .find_map(|(end, side)| Some((self.0.strip_suffix(end)?, Some(*side))));
        found.unwrap_or((&self.0, None))
    }
}

const MOST: usize = 96;
const OF_OLD: &str = ":old-mailbox";
const OF_NEW: &str = ":new-mailbox";

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(thiserror::Error, Clone, PartialEq, Eq, Debug)]
#[error("{code}")]
pub struct MailError {
    pub class: ErrorClass,
    pub code: ErrorCode,
}

/// The class alone decides what the runner does. See CONTRACTS section 6.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorClass {
    Throttled { retry_after: Option<Duration> },
    Transient { retry_after: Option<Duration> },
    Unavailable,
    Rejected,
    Gone,
    Fatal,
    Interrupted,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum Severity {
    Info,
    Warning,
    Blocker,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum RemediationAction {
    None,
    RetryWithBackoff,
    FlattenFolder,
    SanitizeFolderName,
    RenameFolder,
    MergeFolder,
    SkipMessage,
}

#[derive(Clone, Copy, Debug)]
pub struct ErrorRule {
    /// Regex, no letter case, tried in list order.
    pub pattern: &'static str,
    /// Stable public code, for example `IMAP_AUTH_FAILED`.
    pub public_code: &'static str,
    pub diagnosis: &'static str,
    pub suggestion: &'static str,
    pub action: RemediationAction,
    pub severity: Severity,
    /// Path of a page that exists on the site, for example `/docs/connectors/workmail-imap/`.
    pub help: Option<&'static str>,
}
