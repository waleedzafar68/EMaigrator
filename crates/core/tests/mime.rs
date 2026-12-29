#![allow(clippy::unwrap_used)]

use bytes::Bytes;
use emaigrator_core::mime::{
    SplitError, attachments, body_text, is_report, is_sealed, parts, split,
};
use emaigrator_core::{AttachmentMeta, Part, RawMessage};

const TEXT: &str = "Content-Type: text/plain; charset=utf-8\r\n\r\nHello";
const EMPTY_TEXT: &str = "Content-Type: text/plain; charset=utf-8\r\n\r\n";

/// A `multipart/mixed` message with a folded subject, a preamble and an epilogue.
fn mixed(children: &[&str]) -> String {
    let mut out = String::from(
        "From: a@example.com\r\nSubject: Quarterly\r\n numbers\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b1\"\r\n\r\nThe preamble.\r\n",
    );
    for child in children {
        out.push_str("--b1\r\n");
        out.push_str(child);
        out.push_str("\r\n");
    }
    out.push_str("--b1--\r\nThe epilogue.\r\n");
    out
}

/// An attachment of `n` bytes.
fn pdf(name: &str, n: usize) -> String {
    format!(
        "Content-Type: application/pdf; name=\"{name}\"\r\n\
         Content-Disposition: attachment; filename=\"{name}\"\r\n\r\n{}",
        "x".repeat(n)
    )
}

fn raw(text: &str) -> RawMessage {
    RawMessage(Bytes::copy_from_slice(text.as_bytes()))
}

fn cut(message: &str, max: usize) -> (String, Vec<Part>) {
    let (rest, cut) = split(&raw(message), max).ok().unwrap();
    assert!(rest.len() <= max);
    (String::from_utf8(rest.to_vec()).unwrap(), cut)
}

fn failure(message: &str, max: usize) -> Option<SplitError> {
    split(&raw(message), max).err()
}

fn names(list: &[AttachmentMeta]) -> Vec<&str> {
    list.iter()
        .filter_map(|meta| meta.name.as_deref())
        .collect()
}

/// A body that is one base64 or quoted-printable file.
fn encoded(encoding: &str, body: &str) -> String {
    format!(
        "Content-Type: application/pdf; name=\"e.pdf\"\r\n\
         Content-Transfer-Encoding: {encoding}\r\n\r\n{body}"
    )
}

fn offer() -> String {
    format!(
        "Subject: Offer 2024\r\nContent-Type: multipart/mixed; boundary=\"in\"\r\n\r\n\
         --in\r\nContent-Type: text/plain\r\n\r\n{}\r\n--in\r\n{}\r\n--in--\r\n",
        "y".repeat(4000),
        pdf("inside.pdf", 100)
    )
}

#[test]
fn largest_first_and_the_rest_keeps_its_bytes() {
    let (small, big) = (pdf("small.pdf", 500), pdf("big.pdf", 5000));
    let message = mixed(&[TEXT, &small, &big]);

    let (rest, cut_parts) = cut(&message, 2000);
    assert_eq!(rest, mixed(&[TEXT, &small]));
    assert_eq!(cut_parts.len(), 1);
    assert_eq!(cut_parts[0].name, "big.pdf");
    assert_eq!(cut_parts[0].content_type, "application/pdf");
    assert_eq!(cut_parts[0].bytes.len(), 5000);
    assert!(!cut_parts[0].inline);

    let (same, nothing) = cut(&message, message.len());
    assert_eq!(same, message);
    assert!(nothing.is_empty());

    let bare = message.replace("\r\n", "\n");
    let (rest, _) = cut(&bare, 2000);
    assert_eq!(rest, mixed(&[TEXT, &small]).replace("\r\n", "\n"));
}

#[test]
fn graph_new_6_an_attached_mail_can_be_cut() {
    let attached = format!("Content-Type: message/rfc822\r\n\r\n{}", offer());
    let (rest, cut_parts) = cut(&mixed(&[TEXT, &attached]), 1000);
    assert_eq!(rest, mixed(&[TEXT]));
    assert_eq!(cut_parts.len(), 1);
    assert_eq!(cut_parts[0].name, "Offer 2024");
    assert_eq!(cut_parts[0].content_type, "message/rfc822");
    assert_eq!(cut_parts[0].bytes, offer().as_bytes());
}

#[test]
fn graph_new_6_a_body_that_is_one_file_can_be_cut() {
    let message = format!(
        "From: a@example.com\r\nSubject: scan\r\n folded\r\n\
         Content-Type: application/pdf;\r\n name=\"scan.pdf\"\r\n\
         content-transfer-encoding: base64\r\nX-Last: yes\r\n\r\n{}\r\n",
        "JVBERi0x".repeat(200)
    );
    let (rest, cut_parts) = cut(&message, 1000);
    assert_eq!(
        rest,
        format!("From: a@example.com\r\nSubject: scan\r\n folded\r\nX-Last: yes\r\n{EMPTY_TEXT}")
    );
    assert_eq!(cut_parts.len(), 1);
    assert_eq!(cut_parts[0].name, "scan.pdf");
    assert_eq!(cut_parts[0].bytes, "%PDF-1".repeat(200).as_bytes());
}

#[test]
fn a_multipart_never_stays_empty() {
    let message = mixed(&[&pdf("a.pdf", 3000), &pdf("b.pdf", 3000)]);
    let (rest, cut_parts) = cut(&message, 400);
    assert_eq!(rest, mixed(&[EMPTY_TEXT]));
    assert_eq!(cut_parts.len(), 2);
}

#[test]
fn graph_new_8_sealed_mail_is_found_at_any_depth() {
    let file = pdf("a.pdf", 3000);
    let multipart = |kind: &str| {
        format!(
            "Content-Type: multipart/{kind}; boundary=\"s\"\r\n\r\n\
             --s\r\n{TEXT}\r\n--s\r\n{file}\r\n--s--\r\n"
        )
    };
    let mut sealed = Vec::new();
    for kind in ["signed", "encrypted"] {
        sealed.push(multipart(kind));
        sealed.push(mixed(&[&multipart(kind), &file]));
    }
    for kind in ["application/pkcs7-mime", "Application/X-PKCS7-MIME"] {
        sealed.push(format!("Content-Type: {kind}\r\n\r\n{}", "x".repeat(3000)));
    }
    for message in &sealed {
        assert_eq!(
            failure(message, 1000),
            Some(SplitError::Sealed),
            "{message}"
        );
        assert_eq!(cut(message, message.len()).0, *message);
        assert!(is_sealed(&raw(message)), "{message}");
    }

    let attached = format!(
        "Content-Type: message/rfc822\r\n\r\nSubject: inner\r\n{}",
        multipart("signed")
    );
    let (rest, cut_parts) = cut(&mixed(&[TEXT, &attached]), 1000);
    assert_eq!(rest, mixed(&[TEXT]));
    assert_eq!(cut_parts[0].name, "inner");
    assert!(!is_sealed(&raw(&mixed(&[TEXT, &attached]))));
}

#[test]
fn a_bounce_is_a_report_and_a_message_that_holds_one_is_not() {
    let report = mixed(&[TEXT]).replace("multipart/mixed", "Multipart/Report");
    assert!(is_report(&raw(&report)));
    let inner = report.replace("b1", "b2");
    let forwarded = format!("Content-Type: message/rfc822\r\n\r\n{inner}");
    assert!(!is_report(&raw(&mixed(&[TEXT, &forwarded]))));
}

#[test]
fn mail_new_13_an_attached_mail_is_an_attachment() {
    let listed = |head: &str, mail: &str| {
        let attached = format!("Content-Type: message/rfc822{head}\r\n\r\n{mail}");
        attachments(&raw(&mixed(&[TEXT, &attached])))
    };
    assert_eq!(
        listed("", &offer()),
        [AttachmentMeta {
            name: Some("Offer 2024".into()),
            content_type: Some("message/rfc822".into()),
            size: Some(offer().len() as u64),
        }]
    );
    assert_eq!(
        names(&listed("; name=\"kept.eml\"", &offer())),
        ["kept.eml"]
    );
    assert_eq!(names(&listed("", "From: a@b.c\r\n\r\nhi")), ["attachment"]);
}

#[test]
fn other_vectors() {
    // split
    let long = format!("{TEXT}{}", "z".repeat(5000));
    assert_eq!(
        failure(&mixed(&[&long]), 1000),
        Some(SplitError::StillTooLarge)
    );
    assert_eq!(failure(&long, 1000), Some(SplitError::StillTooLarge));
    assert_eq!(
        failure("no header and no blank line", 3),
        Some(SplitError::NotMime)
    );
    assert_eq!(
        cut("no header and no blank line", 100).0,
        "no header and no blank line"
    );

    let photo = format!(
        "Content-Type: image/jpeg; name=\"IMG_1.jpg\"\r\nContent-Disposition: inline\r\n\
         Content-ID: <p1@x>\r\n\r\n{}",
        "j".repeat(3000)
    );
    let (_, cut_parts) = cut(&mixed(&[TEXT, &photo]), 1000);
    assert!(cut_parts[0].inline);
    assert_eq!(cut_parts[0].content_id.as_deref(), Some("p1@x"));

    // A message that ends without its closing line: the last file can still be cut.
    let whole = mixed(&[TEXT, &pdf("a.pdf", 3000)]);
    let truncated = whole.split("\r\n--b1--").next().unwrap();
    let (rest, cut_parts) = cut(truncated, 1000);
    assert!(truncated.starts_with(&rest));
    assert_eq!(cut_parts[0].bytes.len(), 3000);

    // What cannot be cut or decoded safely stays.
    let uuencoded = pdf("u.pdf", 3000).replace(
        "\r\n\r\n",
        "\r\nContent-Transfer-Encoding: x-uuencode\r\n\r\n",
    );
    assert_eq!(
        failure(&mixed(&[TEXT, &uuencoded]), 1000),
        Some(SplitError::StillTooLarge)
    );
    let glued = mixed(&[TEXT, &pdf("a.pdf", 3000)]).replace("x\r\n--b1--", "x--b1--");
    assert_eq!(failure(&glued, 1000), Some(SplitError::StillTooLarge));
    // Past the parser's part limit the last part holds everything that follows.
    let mut many = vec![TEXT.to_owned(); 9_998];
    many.push(pdf("a.pdf", 3000));
    many.extend([TEXT.to_owned(), TEXT.to_owned()]);
    let many = mixed(&many.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(
        failure(&many, many.len() - 1000),
        Some(SplitError::StillTooLarge)
    );

    // attachments
    let calendar = "Content-Type: text/calendar\r\n\r\nBEGIN:VCALENDAR";
    let csv =
        "Content-Type: text/csv\r\nContent-Disposition: attachment; filename=\"t.csv\"\r\n\r\na,b";
    let logo = "Content-Type: image/png\r\nContent-ID: <c1>\r\n\r\npng";
    let list = attachments(&raw(&mixed(&[TEXT, calendar, csv, logo])));
    assert_eq!(names(&list), ["t.csv", "c1"]);

    // body_text
    let html = "Content-Type: text/html\r\n\r\n<p>Hi</p>";
    assert_eq!(body_text(&raw(html)), "<p>Hi</p>");
    assert_eq!(body_text(&raw(&mixed(&[html, TEXT]))), "Hello");
    let latin = "Content-Type: text/plain; charset=iso-8859-1\r\n\
                 Content-Transfer-Encoding: quoted-printable\r\n\r\nGr=FC=DFe";
    assert_eq!(body_text(&raw(latin)), "Grüße");
    assert_eq!(body_text(&raw(&pdf("a.pdf", 3))), "");
    assert_eq!(body_text(&raw("Subject: x\r\n\r\nplain")), "plain");

    // parts
    let message = mixed(&[&pdf("a.pdf", 3), &pdf("a.pdf", 4), &pdf("b.pdf", 5)]);
    let found = parts(&raw(&message), &[1, 2, 3]);
    let found = found.iter().map(|p| (p.name.as_str(), p.bytes.len()));
    assert_eq!(found.collect::<Vec<_>>(), [("a.pdf", 4), ("b.pdf", 5)]);
}

#[test]
fn a_header_line_of_blanks_continues_the_field_before_it() {
    let kept = "From: a@example.com\r\nSubject: long\r\n \r\nTo: b@example.com\r\n\
                Date: Thu, 24 Dec 2026 10:00:00 +0000\r\nMessage-ID: <1@x>\r\n";
    let message = format!(
        "{kept}Content-Type: application/pdf\r\n \t\r\n name=a.pdf\r\n\r\n{}",
        "x".repeat(3000)
    );
    let (rest, _) = cut(&message, 1000);
    assert_eq!(rest, format!("{kept}{EMPTY_TEXT}"));

    // The library also ends the headers at a line such as CR CR LF.
    let message = format!(
        "From: a@example.com\r\r\nContent-Type: application/pdf\r\r\n\
         Subject: last\r\r\n\r\r\n{}",
        "x".repeat(3000)
    );
    let (rest, _) = cut(&message, 1000);
    assert_eq!(
        rest,
        format!("From: a@example.com\r\r\nSubject: last\r\r\n{EMPTY_TEXT}")
    );
    assert_eq!(body_text(&raw(&rest)), "");
}

#[test]
fn a_line_that_only_starts_like_a_boundary_is_never_a_cut() {
    let with_line = |line: &str| {
        let body = format!("{}\r\n{line}\r\n{}", "x".repeat(2000), "x".repeat(2000));
        pdf("a.pdf", 0) + &body
    };
    let closed = mixed(&[TEXT, &with_line("--b1 any words")]);
    let glued = mixed(&[TEXT, &with_line("--b1--anything")]);
    let open = mixed(&[TEXT, &with_line("--b10")]);
    let open = open.split("\r\n--b1--\r\n").next().unwrap();
    // A loose line in a text part shifts the parts that a later cut relies on.
    let text = format!("{TEXT}\r\n--b1 any words\r\nmore");
    let loose = mixed(&[&text, &pdf("a.pdf", 3000)]);
    for message in [&closed, &glued, open, &loose] {
        assert_eq!(
            failure(message, 1500),
            Some(SplitError::StillTooLarge),
            "{message}"
        );
    }

    // Blanks after a boundary line are part of the standard.
    let padded = mixed(&[TEXT, &pdf("a.pdf", 3000)])
        .replace("--b1\r\n", "--b1 \t\r\n")
        .replace("--b1--\r\n", "--b1-- \r\n");
    let (rest, cut_parts) = cut(&padded, 1000);
    assert_eq!(cut_parts[0].bytes.len(), 3000);
    assert_eq!(
        rest,
        mixed(&[TEXT])
            .replace("--b1\r\n", "--b1 \t\r\n")
            .replace("--b1--\r\n", "--b1-- \r\n")
    );
}

#[test]
fn a_damaged_file_is_not_decoded() {
    let good = "JVBERi0x".repeat(100);
    let lost = format!("{}{}", &good[..401], &good[402..]);
    let damaged = [
        (
            "base64",
            format!("{good}\r\n_______________\r\nTo leave the list"),
        ),
        ("base64", lost),
        ("base64", format!("{good}R")),
        ("base64", format!("{good}R==")),
        ("quoted-printable", format!("{}=ZZ", "q".repeat(600))),
    ];
    for (encoding, body) in &damaged {
        let message = mixed(&[TEXT, &encoded(encoding, body)]);
        assert_eq!(
            failure(&message, 300),
            Some(SplitError::StillTooLarge),
            "{body}"
        );
        assert!(parts(&raw(&message), &[0]).is_empty(), "{body}");
    }

    let whole = [
        ("base64", good.replace("Ri0x", " Ri\t0x\r\n"), 600),
        ("base64", format!("{good}QUJDRA"), 604),
        ("base64", format!("{good}QUJDRA="), 604),
        ("base64", format!("{good}QQ==QUJD"), 604),
        (
            "quoted-printable",
            format!("{}=\r\n=4a=", "q".repeat(600)),
            601,
        ),
    ];
    for (encoding, body, length) in &whole {
        let (_, cut_parts) = cut(&mixed(&[TEXT, &encoded(encoding, body)]), 300);
        assert_eq!(cut_parts[0].bytes.len(), *length, "{body}");
    }
}

#[test]
fn graph_new_8_sealed_mail_sent_as_a_plain_file_is_found_at_the_top() {
    for name in ["smime.p7m", "smime.P7S", "certs.p7c", "smime.p7z"] {
        let file = format!(
            "Content-Type: application/octet-stream; name=\"{name}\"\r\n\r\n{}",
            "x".repeat(3000)
        );
        assert_eq!(failure(&file, 1000), Some(SplitError::Sealed), "{name}");
        assert!(is_sealed(&raw(&file)), "{name}");
        let (_, cut_parts) = cut(&mixed(&[TEXT, &file]), 1000);
        assert_eq!(cut_parts[0].name, name);
    }
}

#[test]
fn a_file_that_cannot_be_read_is_not_replaced_by_the_next_one() {
    let broken = pdf("a.pdf", 3).replace(
        "\r\n\r\n",
        "\r\nContent-Transfer-Encoding: x-uuencode\r\n\r\n",
    );
    let message = mixed(&[&broken, &pdf("a.pdf", 4)]);
    assert!(parts(&raw(&message), &[0]).is_empty());
    let found = parts(&raw(&message), &[0, 1]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].bytes.len(), 4);
}

#[test]
fn a_type_without_a_subtype_is_text() {
    let broken = "Content-Type: garbage\r\n\r\nhello";
    assert_eq!(attachments(&raw(broken)), []);
    assert_eq!(body_text(&raw(broken)), "hello");
    assert_eq!(body_text(&raw(&mixed(&[broken]))), "hello");
    let long = format!("{broken}{}", "o".repeat(3000));
    assert_eq!(failure(&long, 1000), Some(SplitError::StillTooLarge));

    let marked = "Content-Type: garbage\r\nContent-Disposition: attachment\r\n\r\nx";
    let list = attachments(&raw(&mixed(&[TEXT, marked])));
    assert_eq!(list[0].content_type.as_deref(), Some("text/plain"));
}

#[test]
fn a_part_with_a_doubled_mime_field_is_not_cut() {
    let file = pdf("a.pdf", 3000);
    let types = format!(
        "Content-Type: multipart/signed; boundary=\"s\"\r\n\
         Content-Type: multipart/mixed; boundary=\"s\"\r\n\r\n\
         --s\r\n{TEXT}\r\n--s\r\n{file}\r\n--s--\r\n"
    );
    let encodings = file.replace(
        "\r\n\r\n",
        "\r\nContent-Transfer-Encoding: base64\r\ncontent-transfer-encoding: 7bit\r\n\r\n",
    );
    for message in [types, mixed(&[TEXT, &encodings])] {
        assert_eq!(
            failure(&message, 1000),
            Some(SplitError::StillTooLarge),
            "{message}"
        );
    }
    assert_eq!(
        SplitError::StillTooLarge.to_string(),
        "cannot be cut small enough"
    );
    // A boundary is case-sensitive, so these two name different ones.
    let boundaries = format!(
        "Content-Type: multipart/mixed; boundary=\"B1\"\r\n{}",
        mixed(&[TEXT, &file])
    );
    assert_eq!(failure(&boundaries, 1000), Some(SplitError::StillTooLarge));

    // The same field twice with one value is read the same by everyone.
    let twice = encoded(
        "base64\r\ncontent-transfer-encoding:BASE64 ",
        &"JVBERi0x".repeat(500),
    );
    let pdf_bytes = "%PDF-1".repeat(500);
    let outer = [
        "",
        "Content-Transfer-Encoding: 7bit\r\nContent-Transfer-Encoding: 7bit\r\n",
        "Content-Type: multipart/mixed; boundary=\"b1\"\r\n",
    ];
    for head in outer {
        let message = format!("{head}{}", mixed(&[TEXT, &twice]));
        let (rest, cut_parts) = cut(&message, 1000);
        assert_eq!(rest, format!("{head}{}", mixed(&[TEXT])));
        assert_eq!(cut_parts[0].bytes, pdf_bytes.as_bytes());
        let found = parts(&raw(&message), &[0]);
        assert_eq!(found[0].bytes, pdf_bytes.as_bytes());
    }
}

/// These results are part of stored identity keys. A change here, also by an update of a
/// library, gives a message that is already migrated a new key, so it would be copied again.
#[test]
fn body_text_has_fixed_results_for_stored_identity_keys() {
    let body = |charset: &str, bytes: &[u8]| {
        let mut message =
            format!("Content-Type: text/plain; charset={charset}\r\n\r\n").into_bytes();
        message.extend_from_slice(bytes);
        body_text(&RawMessage(Bytes::from(message)))
    };
    assert_eq!(body("utf-8", b"a\xff\xfeb"), "a\u{fffd}\u{fffd}b");
    assert_eq!(body("x-unknown", b"a\xe9b"), "a\u{fffd}b");
    assert_eq!(body("shift_jis", b"\x93\xfa\x96\x7b"), "日本");
    assert_eq!(body("iso-2022-jp", b"\x1b$BF|K\\\x1b(B"), "日本");
}

#[test]
fn parts_gives_nothing_that_a_damaged_structure_could_have_broken() {
    let with_line = |line: &str| pdf("a.pdf", 0) + &format!("AAAA\r\n{line}\r\nBBBB");
    let shortened = mixed(&[TEXT, &with_line("--b1 any words")]);
    let closed_early = mixed(&[TEXT, &with_line("--b1--anything")]);
    let undecoded = mixed(&[&encoded(
        "base64\r\nContent-Transfer-Encoding: 7bit",
        "QUJD",
    )]);
    // Past the parser's part limit the last part holds everything that follows.
    let mut many = vec![TEXT.to_owned(); 9_998];
    many.push(pdf("a.pdf", 3));
    many.extend([TEXT.to_owned(), TEXT.to_owned()]);
    let many = mixed(&many.iter().map(String::as_str).collect::<Vec<_>>());

    for message in [&shortened, &closed_early, &undecoded, &many] {
        let files = attachments(&raw(message)).len();
        assert_ne!(files, 0);
        let found = parts(&raw(message), &(0..files).collect::<Vec<_>>());
        let bytes: Vec<_> = found.iter().map(|part| &part.bytes).collect();
        assert!(bytes.is_empty(), "{bytes:?}");
    }
}
