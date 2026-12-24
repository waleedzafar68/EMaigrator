//! Reading, splitting and listing of MIME messages. Kept bytes are never written anew.

use std::{collections::BTreeMap, ops::Range, slice};

use bytes::Bytes;
use mail_parser::{MessageParser, MessagePart, PartFlags};

use crate::{AttachmentMeta, Part, RawMessage, missing_attachments};

#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitError {
    #[error("not MIME")]
    NotMime,
    #[error("signed or encrypted")]
    Sealed,
    #[error("still too large after every attachment is removed")]
    StillTooLarge,
}

const SEALED: [(&str, &str); 4] = [
    ("multipart", "signed"),
    ("multipart", "encrypted"),
    ("application", "pkcs7-mime"),
    ("application", "x-pkcs7-mime"),
];

/// Cuts whole attachments, largest first, until the rest fits. Kept bytes are the original bytes.
pub fn split(raw: &RawMessage, max: usize) -> Result<(Bytes, Vec<Part>), SplitError> {
    let bytes = &raw.0[..];
    if bytes.len() <= max {
        return Ok((raw.0.clone(), Vec::new()));
    }
    let msg = MessageParser::new()
        .parse(bytes)
        .ok_or(SplitError::NotMime)?;
    let sealed = |p: MessagePart<'_>| SEALED.iter().any(|(t, s)| p.is_content_type(t, s));
    if msg.root().parts().any(sealed) {
        return Err(SplitError::Sealed);
    }
    // Past a limit of the parser one part can swallow all that follows it.
    if msg
        .parts()
        .any(|p| p.flags().contains(PartFlags::LIMIT_REACHED))
    {
        return Err(SplitError::StillTooLarge);
    }
    let newline = match bytes.iter().position(|&b| b == b'\n') {
        Some(at) if bytes[..at].ends_with(b"\r") => "\r\n",
        Some(_) => "\n",
        None => "\r\n",
    };
    let empty_text = format!("Content-Type: text/plain; charset=utf-8{newline}{newline}");

    let root = msg.root().root_part();
    let (rest, cut) = if root.is_multipart() {
        cut_children(bytes, msg.root().parts(), max, &empty_text)
    } else if let Some(file) = is_file(&root).then(|| part(&root)).flatten() {
        let rest = without_content_fields(root.raw_headers(), newline, &empty_text);
        (rest, vec![file])
    } else {
        return Err(SplitError::StillTooLarge);
    };
    if rest.len() > max {
        return Err(SplitError::StillTooLarge);
    }
    Ok((rest.into(), cut))
}

pub fn attachments(raw: &RawMessage) -> Vec<AttachmentMeta> {
    let Some(msg) = MessageParser::new().parse(&raw.0[..]) else {
        return Vec::new();
    };
    msg.root()
        .parts()
        .filter(is_file)
        .map(|p| meta(&p))
        .collect()
}

/// The named attachments with their decoded bytes, for a reconcile repair.
pub fn parts(raw: &RawMessage, wanted: &[AttachmentMeta]) -> Vec<Part> {
    let Some(msg) = MessageParser::new().parse(&raw.0[..]) else {
        return Vec::new();
    };
    let mut wanted = wanted.to_vec();
    msg.root()
        .parts()
        .filter(is_file)
        .filter_map(|p| {
            let found = [meta(&p)];
            let at = wanted
                .iter()
                .position(|w| missing_attachments(&found, slice::from_ref(w)).is_empty())?;
            wanted.swap_remove(at);
            part(&p)
        })
        .collect()
}

/// Decoded text body, else HTML body, else empty.
pub fn body_text(raw: &RawMessage) -> String {
    let Some(msg) = MessageParser::new().parse(&raw.0[..]) else {
        return String::new();
    };
    let first = |subtype: &str| {
        msg.root().parts().find(|p| {
            !is_file(p)
                && match p.content_type() {
                    Some(_) => p.is_content_type("text", subtype),
                    None => subtype == "plain",
                }
        })
    };
    first("plain")
        .or_else(|| first("html"))
        .and_then(|p| p.text())
        .unwrap_or_default()
        .into_owned()
}

fn marked_attachment(p: &MessagePart<'_>) -> bool {
    p.content_disposition()
        .is_some_and(|d| d.ctype().eq_ignore_ascii_case("attachment"))
}

/// The one rule for what a file is (GRAPH-31).
fn is_file(p: &MessagePart<'_>) -> bool {
    let kind = p.content_type().map(|c| c.ctype());
    // A multipart whose boundary is nowhere is read as text, and is still no file.
    let multipart = p.is_multipart() || kind.is_some_and(|k| k.eq_ignore_ascii_case("multipart"));
    !multipart
        && (marked_attachment(p)
            || p.is_message()
            || kind.is_some_and(|k| !k.eq_ignore_ascii_case("text")))
}

fn name(p: &MessagePart<'_>) -> String {
    [
        p.attachment_name(),
        p.nested().and_then(|mail| mail.subject()),
        p.content_id(),
    ]
    .into_iter()
    .flatten()
    .find(|name| !name.is_empty())
    .unwrap_or("attachment")
    .to_owned()
}

fn content_type(p: &MessagePart<'_>) -> String {
    match p.content_type() {
        Some(c) => format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")),
        None if p.is_message() => "message/rfc822".to_owned(),
        None => "text/plain".to_owned(),
    }
}

fn meta(p: &MessagePart<'_>) -> AttachmentMeta {
    AttachmentMeta {
        name: Some(name(p)),
        content_type: Some(content_type(p)),
        size: Some(p.decoded_len() as u64),
    }
}

/// `None` for a transfer encoding that we cannot decode: the file would arrive as its encoded text.
fn part(p: &MessagePart<'_>) -> Option<Part> {
    p.has_known_transfer_encoding().then(|| Part {
        name: name(p),
        content_type: content_type(p),
        content_id: p.content_id().map(str::to_owned),
        inline: !marked_attachment(p) && p.content_id().is_some(),
        bytes: p.decoded().into_owned().into(),
    })
}

/// From the line break before the boundary line to the end of the part. `None` when the bytes
/// around the part are not exactly that, because any other cut could damage the message.
fn cut_range(raw: &[u8], p: &MessagePart<'_>) -> Option<Range<usize>> {
    let (head, end) = (p.offset_header() as usize, p.offset_end() as usize);
    let before = raw.get(..head)?.strip_suffix(b"\n")?;
    let mut start = before
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |at| at + 1);
    let boundary_line = before[start..].trim_ascii_end().strip_prefix(b"--")?;
    if boundary_line != p.delimiter()?.as_bytes() {
        return None;
    }
    let after = raw.get(end..)?;
    let next_line = after
        .strip_prefix(b"\r")
        .unwrap_or(after)
        .strip_prefix(b"\n");
    if !after.is_empty() && !next_line.is_some_and(|line| line.starts_with(b"--")) {
        return None;
    }
    if raw[..start].ends_with(b"\n") {
        start -= 1;
        if raw[..start].ends_with(b"\r") {
            start -= 1;
        }
    }
    Some(start..end)
}

fn cut_children<'m>(
    raw: &[u8],
    parts: impl Iterator<Item = MessagePart<'m>>,
    max: usize,
    empty_text: &str,
) -> (Vec<u8>, Vec<Part>) {
    let mut files: Vec<_> = parts
        .filter(|p| is_file(p) && p.parent().is_some())
        .filter_map(|p| Some((cut_range(raw, &p)?, p)))
        .collect();
    files.sort_by_key(|(range, _)| std::cmp::Reverse(range.len()));

    let mut size = raw.len();
    let mut cut = Vec::new();
    // Part id to the bytes that leave and the bytes that take their place.
    let mut edits = BTreeMap::new();
    for (range, p) in files {
        if size <= max {
            break;
        }
        let Some(file) = part(&p) else { continue };
        size -= range.len();
        edits.insert(p.id(), (range, ""));
        cut.push(file);
        // A multipart without parts is not valid: the first one stays, as an empty text part.
        let Some(parent) = p.parent() else { continue };
        if parent.children().all(|c| edits.contains_key(&c.id()))
            && let Some(first) = parent.children().next()
            && let Some((range, text)) = edits.get_mut(&first.id())
        {
            let head = first.offset_header() as usize;
            size += head - range.start + empty_text.len();
            range.start = head;
            *text = empty_text;
        }
    }

    let (mut rest, mut at) = (Vec::with_capacity(size), 0);
    // Part ids grow with the position in the message.
    for (range, text) in edits.into_values() {
        rest.extend_from_slice(&raw[at..range.start]);
        rest.extend_from_slice(text.as_bytes());
        at = range.end;
    }
    rest.extend_from_slice(&raw[at..]);
    (rest, cut)
}

/// The header fields as they were, without those that describe the body, then an empty text body.
fn without_content_fields(headers: &[u8], newline: &str, empty_text: &str) -> Vec<u8> {
    let mut rest = Vec::new();
    let mut keep = true;
    for line in headers.split_inclusive(|&b| b == b'\n') {
        if line.trim_ascii().is_empty() {
            break;
        }
        if !line.starts_with(b" ") && !line.starts_with(b"\t") {
            keep = !line
                .get(..8)
                .is_some_and(|start| start.eq_ignore_ascii_case(b"content-"));
        }
        if keep {
            rest.extend_from_slice(line);
        }
    }
    if !rest.is_empty() && !rest.ends_with(b"\n") {
        rest.extend_from_slice(newline.as_bytes());
    }
    rest.extend_from_slice(empty_text.as_bytes());
    rest
}
