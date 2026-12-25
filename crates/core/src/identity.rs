//! The keys that say when two messages are the same message. They are stored for good: no byte of
//! the input of a hash may change.

use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use time::{OffsetDateTime, UtcOffset};

use crate::{FolderPath, SourceRef, lower};

/// A longer Message-ID is hashed, so that a key always fits an index.
const MAX_ID_BYTES: usize = 512;

/// `mid:<id>`, `midh:<sha256 hex>` when the id is over 512 bytes, `h2:<sha256 hex>` when there is no id,
/// `ref:<sha256 hex of the source reference>` for a message the source cannot read.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct IdentityKey(String);
impl IdentityKey {
    /// `None` when the id is empty after the steps of CORE-3. U+0000 is removed too: PostgreSQL refuses it.
    pub fn from_message_id(raw: &str) -> Option<Self> {
        // Lower case never makes or removes a space or a bracket, so it may come last.
        let id = lower(&clean_message_id(raw)?);
        Some(Self(if id.len() > MAX_ID_BYTES {
            format!("midh:{}", hex(&Sha256::digest(&id)))
        } else {
            format!("mid:{id}")
        }))
    }
    /// SHA-256 over five fields, each as u64 big-endian byte length + UTF-8 bytes, in struct order.
    pub fn from_fields(f: &IdentityFields<'_>) -> Self {
        let fields = [
            &lower(f.from.trim()),
            &lower(f.to.trim()),
            f.subject.trim(),
            &f.date.map_or_else(String::new, utc_seconds),
            f.body.trim(),
        ];
        let mut hash = Sha256::new();
        for field in fields {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
        Self(format!("h2:{}", hex(&hash.finalize())))
    }
    pub fn unreadable(at: &SourceRef) -> Self {
        Self(format!("ref:{}", hex(&Sha256::digest(&at.0))))
    }
    /// A key read back from the ledger.
    pub fn stored(text: String) -> Self {
        Self(text)
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The Message-ID as Graph filters and IMAP searches need it: cleaned, letter case kept, in `<` and `>`.
pub fn bracketed_message_id(raw: &str) -> Option<String> {
    clean_message_id(raw).map(|id| format!("<{id}>"))
}

/// Without U+0000, outer space and one pair of brackets (CORE-3). `None` when nothing is left.
fn clean_message_id(raw: &str) -> Option<String> {
    let text = raw.replace('\0', "");
    let text = text.trim();
    let id = text
        .strip_prefix('<')
        .and_then(|inner| inner.strip_suffix('>'))
        .map_or(text, str::trim);
    (!id.is_empty()).then(|| id.to_owned())
}

/// `2026-01-02T03:04:05Z`, the fraction cut (CORE-6). Empty for a date that has no UTC form.
pub fn utc_seconds(date: OffsetDateTime) -> String {
    date.checked_to_offset(UtcOffset::UTC)
        .map_or_else(String::new, |utc| {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                utc.year(),
                u8::from(utc.month()),
                utc.day(),
                utc.hour(),
                utc.minute(),
                utc.second()
            )
        })
}

/// The connector normalises nothing: `from_fields` applies CORE-4 to CORE-7.
#[derive(Clone, Copy)]
pub struct IdentityFields<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
    pub date: Option<OffsetDateTime>,
    /// Decoded text body, else HTML body, else empty. Hashed after the trim of CORE-5.
    pub body: &'a str,
}
/// Written by hand: the fields are addresses and a body, which never reach a log (G-88).
impl fmt::Debug for IdentityFields<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityFields").finish_non_exhaustive()
    }
}

/// sha256(identity + "\n" + JSON list of source segments [+ "\n" + occurrence, when over 1]). Same in every run.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct MigrationKey(pub [u8; 32]);
impl MigrationKey {
    pub fn new(identity: &IdentityKey, source: &FolderPath, occurrence: u32) -> Self {
        let mut input = format!("{}\n{}", identity.0, json_list(source.segments()));
        if occurrence > 1 {
            input = format!("{input}\n{occurrence}");
        }
        Self(Sha256::digest(input).into())
    }
    pub fn to_hex(self) -> String {
        hex(&self.0)
    }
}

/// The bytes `serde_json` writes for a list of texts. `core` may not use that crate outside tests.
fn json_list(items: &[String]) -> String {
    let mut json = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push('"');
        for c in item.chars() {
            match c {
                '"' => json.push_str("\\\""),
                '\\' => json.push_str("\\\\"),
                '\u{8}' => json.push_str("\\b"),
                '\t' => json.push_str("\\t"),
                '\n' => json.push_str("\\n"),
                '\u{c}' => json.push_str("\\f"),
                '\r' => json.push_str("\\r"),
                // Writing to a String cannot fail.
                '\0'..='\u{1f}' => _ = write!(json, "\\u{:04x}", u32::from(c)),
                _ => json.push(c),
            }
        }
        json.push('"');
    }
    json.push(']');
    json
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Writing to a String cannot fail.
        _ = write!(text, "{byte:02x}");
        text
    })
}
