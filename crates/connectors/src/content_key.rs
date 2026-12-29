//! What every source reads out of a message, by one rule: a message must get the same key from
//! each of them.

use emaigrator_core::{
    Attachments, IdentityFields, IdentityKey, RawMessage, Window, bracketed_message_id, mime,
};
use mail_parser::{AddressList, MessageParser};
use time::OffsetDateTime;

/// A value of the server on one line of a header.
pub fn one_line(value: &[u8]) -> Vec<u8> {
    let clean = |&b: &u8| if b < b' ' { b' ' } else { b };
    value.iter().map(clean).collect()
}

/// The value of a header field without its line breaks, so that every form in which a server gives it
/// is the same. U+0000 goes too (CORE-3).
pub fn unfolded(value: &[u8]) -> Vec<u8> {
    let kept = value.iter().copied().filter(|b| !b"\0\r\n".contains(b));
    one_line(&kept.collect::<Vec<_>>())
}

/// What the listing needs of a header.
#[derive(Default)]
pub struct Head {
    /// Without brackets.
    pub message_id: Option<String>,
    pub subject: Option<String>,
    pub date: Option<OffsetDateTime>,
}

pub fn head(header: &[u8]) -> Head {
    let Some(message) = MessageParser::new().parse(header) else {
        return Head::default();
    };
    let written = || {
        let field = message.headers().get("Message-ID")?;
        Some(String::from_utf8_lossy(field.raw_value()).into_owned())
    };
    let id = message.message_id().map(str::to_owned).or_else(written);
    let id = id.map(|id| unfolded(id.as_bytes()));
    let id = id.and_then(|id| bracketed_message_id(&String::from_utf8_lossy(&id)));
    Head {
        message_id: id.map(|id| id[1..id.len() - 1].to_owned()),
        subject: message.subject().map(str::to_owned),
        date: message
            .date()
            .and_then(|date| OffsetDateTime::from_unix_timestamp(date.to_timestamp()).ok()),
    }
}

/// The key of a message without a Message-ID. From the message itself, so that every source that
/// has the same bytes and the same date gives the same key.
pub fn content_key(raw: &RawMessage, date: Option<OffsetDateTime>) -> IdentityKey {
    let message = MessageParser::new().parse(&raw.0[..]).unwrap_or_default();
    IdentityKey::from_fields(&IdentityFields {
        from: &people(message.from()),
        to: &people(message.to()),
        subject: message.subject().unwrap_or_default(),
        date,
        body: &mime::body_text(raw),
    })
}

/// The files of a whole message. When nobody can parse it, that is not the same as "none".
pub fn files_of(raw: &RawMessage) -> Attachments {
    if MessageParser::new().parse(&raw.0[..]).is_none() {
        return Attachments::Unknown;
    }
    Attachments::Known(mime::attachments(raw))
}

/// `"Name" <address>`, or only the address, joined by a comma and a space (MAIL-I46).
fn people(list: Option<AddressList<'_>>) -> String {
    let one = |mailbox: mail_parser::Mailbox<'_>| {
        let address = mailbox.address().unwrap_or_default();
        match mailbox.name() {
            Some(name) => format!("\"{name}\" <{address}>"),
            None => address.to_owned(),
        }
    };
    let all: Vec<String> = list
        .iter()
        .flat_map(AddressList::mailboxes)
        .map(one)
        .collect();
    all.join(", ")
}

/// A message whose date nobody knows is inside: it must not vanish.
pub fn is_outside(window: Window, date: Option<OffsetDateTime>) -> bool {
    date.is_some_and(|date| {
        window.since.is_some_and(|since| date < since)
            || window.before.is_some_and(|before| date >= before)
    })
}
