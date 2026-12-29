//! Reading, splitting and listing of MIME messages. Kept bytes are never written anew.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    iter,
    ops::Range,
};

use bytes::Bytes;
use mail_parser::{ContentType, Encoding, Message, MessageParser, MessagePart, PartFlags, PartId};

use crate::{AttachmentMeta, Part, RawMessage};

#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitError {
    #[error("not MIME")]
    NotMime,
    #[error("signed or encrypted")]
    Sealed,
    #[error("cannot be cut small enough")]
    StillTooLarge,
}

const SEALED: [(&str, &str); 4] = [
    ("multipart", "signed"),
    ("multipart", "encrypted"),
    ("application", "pkcs7-mime"),
    ("application", "x-pkcs7-mime"),
];

/// The boundary of each multipart of the outer message.
type Boundaries<'m> = HashMap<PartId, &'m str>;

/// Cuts whole attachments, largest first, until the rest fits. Kept bytes are the original bytes.
///
/// `StillTooLarge` also stands for a message whose structure or encoding is damaged, because a
/// wrong cut would lose data.
pub fn split(raw: &RawMessage, max: usize) -> Result<(Bytes, Vec<Part>), SplitError> {
    let bytes = &raw.0[..];
    if bytes.len() <= max {
        return Ok((raw.0.clone(), Vec::new()));
    }
    let msg = MessageParser::new()
        .parse(bytes)
        .ok_or(SplitError::NotMime)?;
    let root = msg.root().root_part();
    if is_sealed_message(&msg) {
        return Err(SplitError::Sealed);
    }
    let boundaries = trusted_boundaries(&msg).ok_or(SplitError::StillTooLarge)?;
    let newline = match bytes.iter().position(|&b| b == b'\n') {
        Some(at) if bytes[..at].ends_with(b"\r") => "\r\n",
        Some(_) => "\n",
        None => "\r\n",
    };
    let empty_text = format!("Content-Type: text/plain; charset=utf-8{newline}{newline}");

    let (rest, cut) = if root.is_multipart() {
        cut_children(bytes, msg.root().parts(), &boundaries, max, &empty_text)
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

/// The files at these places of `attachments`, with their decoded bytes, for a reconcile repair.
///
/// It can return fewer parts than wanted, and the caller must count that as a failed repair. From
/// a message whose structure is damaged it returns none, so that no broken file is uploaded.
pub fn parts(raw: &RawMessage, positions: &[usize]) -> Vec<Part> {
    let Some(msg) = MessageParser::new().parse(&raw.0[..]) else {
        return Vec::new();
    };
    let Some(boundaries) = trusted_boundaries(&msg) else {
        return Vec::new();
    };
    msg.root()
        .parts()
        .filter(is_file)
        .enumerate()
        .filter(|(at, _)| positions.contains(at))
        .map(|(_, p)| p)
        // A file that `split` would not cut out may be shorter than it was.
        .filter(|p| p.parent().is_none() || cut_range(&raw.0, p, &boundaries).is_some())
        .filter_map(|p| part(&p))
        .collect()
}

/// Signed or encrypted: `split` does not cut it, and a repair must not change it.
pub fn is_sealed(raw: &RawMessage) -> bool {
    let msg = MessageParser::new().parse(&raw.0[..]);
    msg.is_some_and(|msg| is_sealed_message(&msg))
}

/// A bounce or a receipt.
pub fn is_report(raw: &RawMessage) -> bool {
    let msg = MessageParser::new().parse(&raw.0[..]);
    msg.is_some_and(|msg| {
        msg.root()
            .root_part()
            .is_content_type("multipart", "report")
    })
}

/// Decoded text body, else HTML body, else empty.
pub fn body_text(raw: &RawMessage) -> String {
    let Some(msg) = MessageParser::new().parse(&raw.0[..]) else {
        return String::new();
    };
    let first = |subtype: &str| {
        msg.root().parts().find(|p| {
            !is_file(p)
                && match declared_type(p) {
                    Some(_) => p.is_content_type("text", subtype),
                    None => subtype == "plain" && !p.is_multipart(),
                }
        })
    };
    first("plain")
        .or_else(|| first("html"))
        .map_or_else(String::new, |p| {
            // The library gives no text for a type without a subtype.
            p.text().map_or_else(
                || String::from_utf8_lossy(&p.decoded()).into_owned(),
                Cow::into_owned,
            )
        })
}

/// The boundaries of the outer message, when its offsets can be trusted. `None` when a limit of
/// the parser was reached, a part does not start after its own boundary line, or a part has a
/// MIME field twice with two values and is read in another way by other readers.
fn trusted_boundaries<'m>(msg: &'m Message<'_>) -> Option<Boundaries<'m>> {
    // Past a limit of the parser one part can swallow all that follows it.
    if msg
        .parts()
        .any(|p| p.flags().contains(PartFlags::LIMIT_REACHED))
    {
        return None;
    }
    let boundaries: Boundaries<'m> = msg
        .root()
        .parts()
        .filter_map(|p| Some((p.id(), p.boundary()?)))
        .collect();
    let trusted = |p: MessagePart<'m>| {
        !has_conflicting_mime_field(&p)
            && p.parent().is_none_or(|parent| {
                let boundary = boundaries.get(&parent.id());
                boundary.is_some_and(|b| boundary_line_start(msg.raw(), &p, b).is_some())
            })
    };
    msg.root().parts().all(trusted).then_some(boundaries)
}

/// A type without a subtype says nothing, so it counts as no type: `text/plain`.
fn declared_type<'m>(p: &MessagePart<'m>) -> Option<ContentType<'m>> {
    p.content_type().filter(|c| c.subtype().is_some())
}

fn is_sealed_message(msg: &Message<'_>) -> bool {
    let sealed = |p: MessagePart<'_>| SEALED.iter().any(|(t, s)| p.is_content_type(t, s));
    msg.root().parts().any(sealed) || is_sealed_file(&msg.root().root_part())
}

/// Encrypted or signed mail sent as a plain file, when it is the whole message (RFC 8551, 3.10).
fn is_sealed_file(root: &MessagePart<'_>) -> bool {
    root.is_content_type("application", "octet-stream")
        && root.attachment_name().is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            ["p7m", "p7s", "p7c", "p7z"]
                .iter()
                .any(|end| name.ends_with(end))
        })
}

/// Readers disagree on which of two such fields counts, unless both say the same. A boundary is
/// case-sensitive, so only for the encoding does letter case not count.
fn has_conflicting_mime_field(p: &MessagePart<'_>) -> bool {
    [("Content-Type", false), ("Content-Transfer-Encoding", true)]
        .into_iter()
        .any(|(field, any_case)| {
            let mut values = p.headers().all(field).map(|h| h.raw_value().trim_ascii());
            let first = values.next().unwrap_or_default();
            values.any(|value| {
                if any_case {
                    !value.eq_ignore_ascii_case(first)
                } else {
                    value != first
                }
            })
        })
}

fn marked_attachment(p: &MessagePart<'_>) -> bool {
    p.content_disposition()
        .is_some_and(|d| d.ctype().eq_ignore_ascii_case("attachment"))
}

/// The one rule for what a file is (GRAPH-31).
fn is_file(p: &MessagePart<'_>) -> bool {
    let kind = declared_type(p).map(|c| c.ctype());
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
    match declared_type(p) {
        Some(c) => format!("{}/{}", c.ctype(), c.subtype().unwrap_or_default()),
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

/// `None` when the file cannot be decoded without loss: it would arrive broken.
fn part(p: &MessagePart<'_>) -> Option<Part> {
    // The library reports an unknown encoding, a byte that is no base64 and a bad escape.
    let (bytes, problems) = p.decoded_checked();
    let lost = p.encoding() == Encoding::Base64 && !has_whole_base64(p.raw_body());
    (problems.is_empty() && !lost).then(|| Part {
        name: name(p),
        content_type: content_type(p),
        content_id: p.content_id().map(str::to_owned),
        inline: !marked_attachment(p) && p.content_id().is_some(),
        bytes: bytes.into_owned().into(),
    })
}

/// The library drops a lost character without a word. It shows before `=` or at the end, as one
/// symbol left over (no whole byte) or as unused bits that no encoder sets.
/// shortcut: a loss can also leave whole groups or zero bits; the bytes cannot show it, so it passes.
fn has_whole_base64(body: &[u8]) -> bool {
    let (mut symbols, mut last) = (0, 0);
    for &byte in body.iter().filter(|b| !b.is_ascii_whitespace()).chain(b"=") {
        let value = match byte {
            b'=' => {
                let unused = match symbols {
                    0 => 0,
                    2 => 0b1111,
                    3 => 0b11,
                    _ => return false,
                };
                if last & unused != 0 {
                    return false;
                }
                symbols = 0;
                continue;
            }
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        (symbols, last) = ((symbols + 1) % 4, value);
    }
    true
}

/// Where the line before the part starts, when that line is exactly `--` and `boundary`.
fn boundary_line_start(raw: &[u8], p: &MessagePart<'_>, boundary: &str) -> Option<usize> {
    let before = raw.get(..p.offset_header() as usize)?.strip_suffix(b"\n")?;
    let start = before
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |at| at + 1);
    let mark = before[start..].trim_ascii_end().strip_prefix(b"--")?;
    (mark == boundary.as_bytes()).then_some(start)
}

/// True at the end of the message, and before a line that is exactly a boundary line of a
/// multipart around the part.
fn ends_before_boundary(after: &[u8], p: &MessagePart<'_>, boundaries: &Boundaries<'_>) -> bool {
    if after.is_empty() {
        return true;
    }
    let after = after.strip_prefix(b"\r").unwrap_or(after);
    let Some(next) = after.strip_prefix(b"\n") else {
        return false;
    };
    let line = next.split(|&b| b == b'\n').next().unwrap_or_default();
    let Some(mark) = line.trim_ascii_end().strip_prefix(b"--") else {
        return false;
    };
    iter::successors(p.parent(), MessagePart::parent)
        .filter_map(|around| boundaries.get(&around.id()))
        .any(|boundary| {
            let tail = mark.strip_prefix(boundary.as_bytes());
            tail.is_some_and(|tail| tail.is_empty() || tail == b"--")
        })
}

/// From the line break before the boundary line to the end of the part. `None` when the bytes
/// around the part are not exactly that, because any other cut could damage the message.
fn cut_range(raw: &[u8], p: &MessagePart<'_>, boundaries: &Boundaries<'_>) -> Option<Range<usize>> {
    let boundary = boundaries.get(&p.parent()?.id())?;
    let mut start = boundary_line_start(raw, p, boundary)?;
    let end = p.offset_end() as usize;
    if !ends_before_boundary(raw.get(end..)?, p, boundaries) {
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
    boundaries: &Boundaries<'_>,
    max: usize,
    empty_text: &str,
) -> (Vec<u8>, Vec<Part>) {
    let mut files: Vec<_> = parts
        .filter(is_file)
        .filter_map(|p| Some((cut_range(raw, &p, boundaries)?, p)))
        .collect();
    files.sort_by_key(|(range, _)| std::cmp::Reverse(range.len()));

    let mut size = raw.len();
    let mut cut = Vec::new();
    // Part id to the bytes that leave and the bytes that take their place.
    let mut edits = BTreeMap::new();
    // Multipart id to the number of its parts that stay.
    let mut staying = HashMap::new();
    for (range, p) in files {
        if size <= max {
            break;
        }
        let Some(file) = part(&p) else { continue };
        size -= range.len();
        edits.insert(p.id(), (range, ""));
        cut.push(file);
        let Some(parent) = p.parent() else { continue };
        let left = staying
            .entry(parent.id())
            .or_insert_with(|| parent.children().len());
        *left -= 1;
        // A multipart without parts is not valid: the first one stays, as an empty text part.
        if *left == 0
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
        if line == b"\n" || line == b"\r\n" {
            break;
        }
        // A line of blanks or one that starts with a blank continues the field before it.
        let continues = line.starts_with(b" ") || line.starts_with(b"\t");
        if !continues && !line.trim_ascii().is_empty() {
            keep = !line
                .get(..8)
                .is_some_and(|start| start.eq_ignore_ascii_case(b"content-"));
        }
        if keep {
            rest.extend_from_slice(line);
        }
    }
    // The parser also ends the headers at a line such as CR CR LF. It must not stay before ours.
    while let Some(line) = rest
        .split_inclusive(|&b| b == b'\n')
        .next_back()
        .filter(|line| line.trim_ascii().is_empty())
    {
        let kept = rest.len() - line.len();
        rest.truncate(kept);
    }
    if !rest.is_empty() && !rest.ends_with(b"\n") {
        rest.extend_from_slice(newline.as_bytes());
    }
    rest.extend_from_slice(empty_text.as_bytes());
    rest
}
