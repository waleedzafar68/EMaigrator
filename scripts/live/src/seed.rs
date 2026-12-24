//! The 12 messages every live check compares against, and the code that places and counts them.
use crate::imap::{Imap, describe};
use base64::{Engine, prelude::BASE64_STANDARD};
use io_imap::{
    client::{ImapClientAsync, ImapClientError},
    rfc3501::append::ImapMessageAppendOptions,
    types::{
        flag::Flag,
        mailbox::{ListMailbox, Mailbox},
        status::{StatusDataItem, StatusDataItemName},
    },
};
use std::{collections::BTreeSet, error::Error};
use tokio::io::{AsyncRead, AsyncWrite};

pub const TOP: &str = "emaigrator-live";

pub struct Seed {
    /// Path below `emaigrator-live`.
    pub folder: &'static [&'static str],
    pub message_id: Option<&'static str>,
    pub internal_date: &'static str,
    pub flags: &'static str,
    pub mime: Vec<u8>,
}

fn base64_lines(data: &[u8]) -> String {
    let b = BASE64_STANDARD.encode(data);
    b.as_bytes().chunks(76).map(|l| std::str::from_utf8(l).expect("base64 is ASCII")).collect::<Vec<_>>().join("\r\n")
}

fn plain(text: &str) -> String {
    format!("Content-Type: text/plain; charset=us-ascii\r\n\r\n{text}\r\n")
}

fn multipart(kind: &str, parts: [&str; 2]) -> String {
    // The mark between parts is fixed, so two calls give the same bytes.
    let [a, b] = parts;
    format!("Content-Type: {kind}; boundary=\"live-part\"\r\n\r\n--live-part\r\n{a}\r\n--live-part\r\n{b}\r\n--live-part--\r\n")
}

pub fn seed() -> Vec<Seed> {
    let big: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
    let big = format!(
        "Content-Type: application/octet-stream; name=\"big.bin\"\r\nContent-Disposition: attachment; filename=\"big.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
        base64_lines(&big)
    );
    let attached = format!(
        "Content-Type: message/rfc822\r\nContent-Disposition: attachment\r\n\r\nFrom: Inner Sender <inner@example.com>\r\nSubject: attached message\r\nDate: Wed, 31 Jan 2024 22:00:00 +0000\r\n{}",
        plain("inside")
    );
    let signature = format!(
        "Content-Type: application/pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
        base64_lines(b"made-up signature, signs nothing")
    );
    let text = plain("live check");
    let see = plain("see the attachment");
    let signed = multipart(
        "multipart/signed; protocol=\"application/pkcs7-signature\"; micalg=sha-256",
        [&plain("signed text"), &signature],
    );

    let mut all = Vec::new();
    let mut add = |folder, message_id: Option<&'static str>, internal_date, flags, content: &str| {
        let n = all.len() + 1;
        let id = message_id.map(|i| format!("Message-ID: {i}\r\n")).unwrap_or_default();
        let mime = format!(
            "From: Seed Sender <sender@example.com>\r\nTo: Test Person <test.person@example.com>\r\nSubject: live {n:02}\r\nDate: Wed, 31 Jan 2024 22:00:00 +0000\r\n{id}MIME-Version: 1.0\r\n{content}"
        );
        all.push(Seed { folder, message_id, internal_date, flags, mime: mime.into_bytes() });
    };
    add(&[], Some("<live-01@example.com>"), "01-Feb-2024 10:11:12 +0300", r"\Seen \Flagged", &text);
    add(&[], Some("<live-02@example.com>"), "09-Jan-2026 23:30:00 -0800", r"\Answered", &text);
    add(&[], None, "02-Feb-2024 08:00:00 +0000", "", &text);
    add(&[], Some("<live-04@example.com>"), "03-Feb-2024 08:00:00 +0000", "", &plain("first"));
    add(&[], Some("<live-04@example.com>"), "04-Feb-2024 08:00:00 +0000", "", &plain("second"));
    add(&[], Some("<live-06@example.com>"), "05-Feb-2024 08:00:00 +0000", r"\Draft", &text);
    add(&[], Some("<live-07@example.com>"), "06-Feb-2024 08:00:00 +0000", r"\Seen", &multipart("multipart/mixed", [&see, &big]));
    add(&[], Some("<live-08@example.com>"), "07-Feb-2024 08:00:00 +0000", "", &multipart("multipart/mixed", [&see, &attached]));
    add(&[], Some("<live-09@example.com>"), "08-Feb-2024 08:00:00 +0000", "", &signed);
    add(&[], Some("<live-10@example.com>"), "10-Feb-2024 08:00:00 +0000", "",
        "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nGrüße\r\n");
    add(&["Projects", "2024", "Q1"], Some("<live-11@example.com>"), "11-Feb-2024 08:00:00 +0000", "", &text);
    add(&["Grüße"], Some("<live-12@example.com>"), "12-Feb-2024 08:00:00 +0000", "", &text);
    all
}

fn path(separator: char, folder: &[&str]) -> String {
    folder.iter().fold(TOP.to_owned(), |p, part| format!("{p}{separator}{part}"))
}

/// The library writes non-ASCII names as modified UTF-7.
fn mailbox(name: String) -> Result<Mailbox<'static>, Box<dyn Error>> {
    Ok(Mailbox::try_from(name)?)
}

async fn separator<S: AsyncRead + AsyncWrite + Unpin + Send>(c: &mut Imap<S>) -> Result<char, Box<dyn Error>> {
    let root = c.list(Mailbox::try_from("")?, ListMailbox::try_from("")?).await?.data;
    Ok(root.first().and_then(|r| r.1).ok_or("the server names no folder separator")?.inner())
}

fn half_done(what: &str, e: ImapClientError) -> String {
    format!("{what} was not placed: {}. Delete the folder {TOP} by hand, then run again", describe(&e))
}

/// Creates the folders and appends the 12 messages. Stops before any change when the top folder exists.
pub async fn place<S: AsyncRead + AsyncWrite + Unpin + Send>(c: &mut Imap<S>) -> Result<(), Box<dyn Error>> {
    let sep = separator(c).await?;
    let top = c.list(Mailbox::try_from("")?, ListMailbox::try_from(TOP)?).await?;
    // A line the library cannot read may be the folder itself.
    if !top.skipped.is_empty() {
        return Err("a line of the folder list cannot be read: nothing was changed".into());
    }
    if !top.data.is_empty() {
        return Err(format!("the folder {TOP} is already there: delete it by hand, then run again").into());
    }
    let seeds = seed();
    // A set in path order: a parent comes before its children.
    let folders: BTreeSet<&[&str]> = seeds.iter().flat_map(|s| (0..=s.folder.len()).map(|n| &s.folder[..n])).collect();
    for folder in folders {
        c.create(mailbox(path(sep, folder))?).await.map_err(|e| half_done("a folder", e))?;
    }
    for (n, s) in (1..).zip(&seeds) {
        let flags = s.flags.split_whitespace().map(|f| match f {
            r"\Seen" => Flag::Seen,
            r"\Flagged" => Flag::Flagged,
            r"\Answered" => Flag::Answered,
            r"\Draft" => Flag::Draft,
            other => unreachable!("seed flag {other}"),
        });
        let date = chrono::DateTime::parse_from_str(s.internal_date, "%d-%b-%Y %H:%M:%S %z")?;
        let opts = ImapMessageAppendOptions { flags: flags.collect(), date: Some(date.try_into()?), non_sync: false };
        // Never repeated: an APPEND whose answer is lost may have landed.
        c.append_from(mailbox(path(sep, s.folder))?, s.mime.len().try_into()?, opts, &mut &s.mime[..])
            .await
            .map_err(|e| half_done(&format!("message {n}"), e))?;
    }
    Ok(())
}

/// `STATUS` of the four seeded folders. Ok and Err both say what each one holds.
pub async fn counts<S: AsyncRead + AsyncWrite + Unpin + Send>(c: &mut Imap<S>) -> Result<String, Box<dyn Error>> {
    let sep = separator(c).await?;
    let seeds = seed();
    let (mut seen, mut good) = (Vec::new(), true);
    for folder in [&[][..], &["Projects"], &["Projects", "2024", "Q1"], &["Grüße"]] {
        let want = seeds.iter().filter(|s| s.folder == folder).count();
        let items = c.status(mailbox(path(sep, folder))?, vec![StatusDataItemName::Messages].into()).await?.data;
        let got = items.iter().find_map(|i| match i {
            StatusDataItem::Messages(n) => Some(*n as usize),
            _ => None,
        });
        good &= got == Some(want);
        let got = got.map_or("no count".to_owned(), |n| n.to_string());
        seen.push(format!("{} {got} of {want}", folder.last().unwrap_or(&TOP)));
    }
    let seen = seen.join(", ");
    if good { Ok(seen) } else { Err(seen.into()) }
}
