//! A test message, written by hand: a mail library adds its own Message-ID and Date.

use std::fmt::Write;

const BOUNDARY: &str = "emaigrator-testkit";

/// RFC 822 message with the given parts. `marker` goes into the body for the no-body scan.
pub fn message(
    message_id: Option<&str>,
    subject: &str,
    marker: &str,
    attachments: &[(&str, usize)],
) -> Vec<u8> {
    let mut text = String::from(
        "From: sender@example.com\r\n\
         To: recipient@example.com\r\n\
         Date: Mon, 1 Jan 2024 00:00:00 +0000\r\n",
    );
    if let Some(id) = message_id {
        let _ = write!(text, "Message-ID: {id}\r\n");
    }
    let _ = write!(
        text,
        "Subject: {subject}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"{BOUNDARY}\"\r\n\r\n\
         --{BOUNDARY}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\n\
         {marker}"
    );
    for (name, size) in attachments {
        let _ = write!(
            text,
            "\r\n--{BOUNDARY}\r\n\
             Content-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\r\n"
        );
        // Lines of 76 bytes. A line end that does not fit whole is left out: no lone CR.
        text.extend((0..*size).map(|at| match at % 76 {
            74 if at + 1 < *size => '\r',
            75 => '\n',
            _ => 'x',
        }));
    }
    let _ = write!(text, "\r\n--{BOUNDARY}--\r\n");
    text.into_bytes()
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{RawMessage, mime};

    use super::message;

    #[test]
    fn the_parts_come_back_with_their_exact_size() {
        for size in [0, 74, 75, 5_000] {
            let files = [("a.bin", size), ("b.bin", size)];
            let raw =
                RawMessage(message(Some("<a@example.com>"), "s", "marker-7319", &files).into());
            let found: Vec<_> = mime::attachments(&raw)
                .into_iter()
                .map(|a| (a.name.unwrap(), a.size.unwrap()))
                .collect();
            let size = size as u64;
            assert_eq!(
                found,
                [("a.bin".to_owned(), size), ("b.bin".to_owned(), size)]
            );
            assert_eq!(mime::body_text(&raw), "marker-7319");
        }
    }

    #[test]
    fn the_same_input_gives_the_same_bytes_and_no_id_is_made_up() {
        let without = message(None, "s", "m", &[("a.bin", 200)]);
        assert_eq!(without, message(None, "s", "m", &[("a.bin", 200)]));
        let without = String::from_utf8(without).unwrap();
        assert!(!without.contains("Message-ID"));
        // Lines of 76 bytes, the line end included.
        assert!(without.split("\r\n").all(|line| line.len() <= 74));
        let with = String::from_utf8(message(Some("<a@b>"), "s", "m", &[])).unwrap();
        assert!(with.contains("\r\nMessage-ID: <a@b>\r\n"));
    }
}
