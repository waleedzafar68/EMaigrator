//! What a message and a folder name look like on an IMAP line.

use std::fmt::Write as _;

use base64::{
    Engine as _,
    alphabet::IMAP_MUTF7,
    engine::{GeneralPurpose, general_purpose::NO_PAD, general_purpose::STANDARD},
};
use mail_parser::{AddressList, Headers, Message, MessageParser, MessagePart};

/// Modified UTF-7 (RFC 3501, 5.1.3).
pub fn utf7(name: &str) -> String {
    let mut out = String::new();
    let mut wide: Vec<u8> = Vec::new();
    let flush = |wide: &mut Vec<u8>, out: &mut String| {
        if !wide.is_empty() {
            let text = GeneralPurpose::new(&IMAP_MUTF7, NO_PAD).encode(&*wide);
            let _ = write!(out, "&{text}-");
            wide.clear();
        }
    };
    for c in name.chars() {
        if !(' '..='~').contains(&c) {
            let mut units = [0; 2];
            wide.extend(
                c.encode_utf16(&mut units)
                    .iter()
                    .flat_map(|u| u.to_be_bytes()),
            );
            continue;
        }
        flush(&mut wide, &mut out);
        out.push(c);
        if c == '&' {
            out.push('-');
        }
    }
    flush(&mut wide, &mut out);
    out
}

/// The name behind modified UTF-7. `None` for one that no client may send: with other signs than
/// ASCII, or written in another way than [`utf7`] writes it.
pub fn from_utf7(wire: &str) -> Option<String> {
    let mut parts = wire.split('&');
    let mut out = parts.next()?.to_owned();
    for part in parts {
        let (code, after) = part.split_once('-')?;
        if code.is_empty() {
            out.push('&');
        } else {
            let bytes = GeneralPurpose::new(&IMAP_MUTF7, NO_PAD).decode(code).ok()?;
            let units = bytes
                .as_chunks()
                .0
                .iter()
                .map(|two| u16::from_be_bytes(*two));
            out.push_str(&String::from_utf16(&units.collect::<Vec<_>>()).ok()?);
        }
        out.push_str(after);
    }
    (utf7(&out) == wire).then_some(out)
}

/// A quoted string, or a literal for bytes that a quoted string cannot hold.
pub fn string(text: &[u8]) -> Vec<u8> {
    if text.iter().all(|b| (b' '..=b'~').contains(b)) {
        let mut out = vec![b'"'];
        for &b in text {
            if b == b'"' || b == b'\\' {
                out.push(b'\\');
            }
            out.push(b);
        }
        out.push(b'"');
        return out;
    }
    literal(text)
}

pub fn literal(bytes: &[u8]) -> Vec<u8> {
    let mut out = format!("{{{}}}\r\n", bytes.len()).into_bytes();
    out.extend_from_slice(bytes);
    out
}

fn nstring(text: Option<&[u8]>) -> Vec<u8> {
    text.map_or_else(|| b"NIL".to_vec(), string)
}

fn parse(mime: &[u8]) -> Message<'_> {
    MessageParser::new().parse(mime).unwrap_or_default()
}

/// The header block with its empty line.
pub fn header_block(mime: &[u8]) -> &[u8] {
    if mime.starts_with(b"\r\n") {
        return &mime[..2];
    }
    let end = mime.windows(4).position(|w| w == b"\r\n\r\n");
    &mime[..end.map_or(mime.len(), |at| at + 4)]
}

pub fn envelope(mime: &[u8]) -> Vec<u8> {
    envelope_of(parse(mime).headers())
}

/// Every value of a field, each on one line.
pub fn values(mime: &[u8], name: &str) -> Vec<String> {
    let lines = String::from_utf8_lossy(header_block(mime)).replace("\r\n ", " ");
    let lines = lines.replace("\r\n\t", "\t");
    let fields = lines.split("\r\n").filter_map(|line| line.split_once(':'));
    let of_name = fields.filter(|(field, _)| field.trim().eq_ignore_ascii_case(name));
    of_name.map(|(_, value)| value.to_owned()).collect()
}

/// The value of a field as it was written, on one line.
fn raw_value(headers: Headers<'_>, name: &str) -> Option<Vec<u8>> {
    let value = headers.get(name)?.raw_value();
    let line: Vec<u8> = value
        .iter()
        .copied()
        .filter(|b| !b"\r\n".contains(b))
        .collect();
    Some(line.trim_ascii().to_vec())
}

fn envelope_of(headers: Headers<'_>) -> Vec<u8> {
    let text = |name| nstring(raw_value(headers, name).as_deref());
    let from = addresses(headers.from());
    // RFC 3501: a server that finds no sender puts the author there.
    let or_from = |list: Option<AddressList<'_>>| {
        list.map_or_else(|| from.clone(), |list| addresses(Some(list)))
    };
    let fields = [
        text("Date"),
        text("Subject"),
        from.clone(),
        or_from(headers.sender()),
        or_from(headers.reply_to()),
        addresses(headers.to()),
        addresses(headers.cc()),
        addresses(headers.bcc()),
        text("In-Reply-To"),
        text("Message-ID"),
    ];
    list(&fields)
}

fn list(fields: &[Vec<u8>]) -> Vec<u8> {
    [b"(", &fields.join(&b' ')[..], b")"].concat()
}

fn addresses(found: Option<AddressList<'_>>) -> Vec<u8> {
    let mut out = Vec::new();
    for mailbox in found.iter().flat_map(AddressList::mailboxes) {
        let name = mailbox.name().map(|name| {
            if name.is_ascii() {
                name.to_owned()
            } else {
                format!("=?utf-8?B?{}?=", STANDARD.encode(name))
            }
        });
        let address = mailbox.address().unwrap_or_default();
        let (local, domain) = address.rsplit_once('@').unwrap_or((address, ""));
        out.extend(list(&[
            nstring(name.as_deref().map(str::as_bytes)),
            b"NIL".to_vec(),
            string(local.as_bytes()),
            string(domain.as_bytes()),
        ]));
    }
    if out.is_empty() {
        return b"NIL".to_vec();
    }
    [b"(", &out[..], b")"].concat()
}

/// Made from the real MIME tree. A parameter keeps the name and the value that the message has,
/// for example `filename*`, as common servers do.
pub fn body_structure(mime: &[u8]) -> Vec<u8> {
    structure(&parse(mime).root().root_part())
}

fn structure(part: &MessagePart<'_>) -> Vec<u8> {
    let headers = part.headers();
    let kind = raw_value(headers, "Content-Type").unwrap_or_else(|| {
        let kind: &[u8] = if part.is_message() {
            b"message/rfc822"
        } else {
            b"text/plain"
        };
        kind.to_vec()
    });
    let (kind, parameters) = parameters(&kind);
    let disposition = raw_value(headers, "Content-Disposition").map_or_else(
        || b"NIL".to_vec(),
        |value| {
            let (kind, parameters) = self::parameters(&value);
            list(&[string(&kind), parameters])
        },
    );
    let (kind, subtype) = match kind.iter().position(|&b| b == b'/') {
        Some(at) => (&kind[..at], &kind[at + 1..]),
        None => (&kind[..], &b""[..]),
    };
    let nil = || b"NIL".to_vec();
    if part.is_multipart() {
        let children: Vec<u8> = part
            .children()
            .flat_map(|child| structure(&child))
            .collect();
        return list(&[
            children,
            string(subtype),
            parameters,
            disposition,
            nil(),
            nil(),
        ]);
    }
    let body = part.raw_body();
    let lines = || {
        let lines = body.split(|&b| b == b'\n').count() - 1;
        lines.to_string().into_bytes()
    };
    let encoding = raw_value(headers, "Content-Transfer-Encoding");
    let mut fields = vec![
        string(kind),
        string(subtype),
        parameters,
        nstring(raw_value(headers, "Content-ID").as_deref()),
        nstring(raw_value(headers, "Content-Description").as_deref()),
        string(encoding.as_deref().unwrap_or(b"7bit")),
        body.len().to_string().into_bytes(),
    ];
    if let Some(mail) = part.nested() {
        fields.extend([
            envelope_of(mail.headers()),
            structure(&mail.root_part()),
            lines(),
        ]);
    } else if kind.eq_ignore_ascii_case(b"text") {
        fields.push(lines());
    }
    fields.extend([nil(), disposition, nil(), nil()]);
    list(&fields)
}

/// Splits `text/plain; charset="utf-8"` into the value and the list of its parameters.
fn parameters(value: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut pieces = vec![Vec::new()];
    let (mut quoted, mut escaped) = (false, false);
    for &b in value {
        let piece = pieces.last_mut();
        match b {
            b'"' if !escaped => quoted = !quoted,
            b'\\' if quoted && !escaped => {
                escaped = true;
                continue;
            }
            b';' if !quoted => pieces.push(Vec::new()),
            // Only blanks between quotes belong to the value.
            b' ' | b'\t' if !quoted => {}
            _ => piece.into_iter().for_each(|piece| piece.push(b)),
        }
        escaped = false;
    }
    let mut pieces = pieces.into_iter();
    let first = pieces.next().unwrap_or_default();
    let mut fields = Vec::new();
    for piece in pieces {
        if let Some(at) = piece.iter().position(|&b| b == b'=') {
            fields.push(string(&piece[..at]));
            fields.push(string(&piece[at + 1..]));
        }
    }
    let fields = if fields.is_empty() {
        b"NIL".to_vec()
    } else {
        list(&fields)
    };
    (first, fields)
}
