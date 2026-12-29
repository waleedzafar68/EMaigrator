mod common;
use chrono::DateTime;
use common::{Step::*, scripted};
use io_imap::client::ImapClientAsync;
use io_imap::rfc3501::{append::ImapMessageAppendOptions, fetch::ImapMessageFetchOptions, search::ImapMessageSearchOptions};
use io_imap::types::{
    core::Vec1, fetch::{MacroOrMessageDataItemNames, MessageDataItem, MessageDataItemName as N},
    flag::Flag, mailbox::{ListMailbox, Mailbox}, search::SearchKey, sequence::SequenceSet,
};
use live::imap::Imap;
use std::num::NonZeroU32;
use tokio::io::DuplexStream;

const MIME: &[u8] = b"Subject: x\r\n\r\nbody \xff\xfe 8bit\r\n";
const HI: &str = "* OK [CAPABILITY IMAP4rev1 IMAP4rev2 UIDPLUS] ready\r\n";

async fn login(io: DuplexStream) -> Imap<DuplexStream> {
    let mut c = Imap::new(io, 32 << 20);
    c.greeting().await.unwrap();
    c.login("u@example.test", "p\"w", Default::default()).await.unwrap();
    c
}
fn day(s: &str) -> io_imap::types::datetime::NaiveDate {
    s.parse::<chrono::NaiveDate>().unwrap().try_into().unwrap()
}
fn meta_items() -> MacroOrMessageDataItemNames<'static> {
    vec![N::Uid, N::Flags, N::InternalDate, N::Rfc822Size, N::Envelope, N::BodyStructure].into()
}
fn uid(n: u32) -> NonZeroU32 { NonZeroU32::new(n).unwrap() }

#[tokio::test]
async fn list_examine_search_fetch_append() {
    let mut body = format!("* 1 FETCH (UID 7 BODY[] {{{}}}\r\n", MIME.len()).into_bytes();
    body.extend_from_slice(MIME);
    body.extend_from_slice(b")\r\n{tag} OK done\r\n");
    let (io, h) = scripted(HI, vec![
        Cmd("LOGIN u@example.test \"p\\\"w\"", b"{tag} OK in\r\n".to_vec()),
        Cmd("LIST", b"* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent &- &AOk-t&AOk-\"\r\n* LIST (\\Noselect) NIL Flat\r\n{tag} OK done\r\n".to_vec()),
        Cmd("EXAMINE", b"* 3 EXISTS\r\n* OK [UIDVALIDITY 99] v\r\n* OK [UIDNEXT 8] n\r\n* LIST () \"/\" INBOX\r\n{tag} OK [READ-ONLY] ok\r\n".to_vec()),
        Cmd("UID SEARCH SINCE \"01-Jan-2024\" BEFORE \"01-Mar-2024\"", b"* SEARCH 7 9\r\n{tag} OK done\r\n".to_vec()),
        Cmd("UID FETCH 7", format!("* 1 FETCH (UID 7 FLAGS (\\Seen \\Flagged) INTERNALDATE \"01-Feb-2024 10:11:12 +0300\" RFC822.SIZE {0} \
             ENVELOPE (\"Thu, 1 Feb 2024 10:11:12 +0300\" \"x\" NIL NIL NIL NIL NIL NIL NIL \"<a@b>\") \
             BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"8BIT\" 14 1))\r\n{{tag}} OK done\r\n", MIME.len()).into_bytes()),
        Cmd("BODY.PEEK[]", body),
        Cmd("APPEND INBOX (\\Seen \\Flagged) \"01-Feb-2024 10:11:12 +0300\"", b"* 4 EXISTS\r\n+ go\r\n".to_vec()),
        Literal(MIME.len(), b"* 5 EXISTS\r\n{tag} OK [APPENDUID 99 8] done\r\n".to_vec()),
    ]);
    let mut s = login(io).await;

    let l = s.list(Mailbox::try_from("").unwrap(), ListMailbox::try_from("*").unwrap()).await.unwrap().data;
    let Mailbox::Other(name) = &l[0].0 else { panic!() };
    assert_eq!(std::str::from_utf8(name.inner().as_ref()).unwrap(), "Sent & été", "crate decodes modified UTF-7");
    assert_eq!(l[0].1.map(|c| c.inner()), Some('/'));
    assert!(l[0].2.iter().any(|a| a.to_string().eq_ignore_ascii_case("\\Sent")));
    assert!(l[1].1.is_none());

    let mb = s.examine(Mailbox::Inbox, Default::default()).await.unwrap().data;
    assert_eq!((mb.exists, mb.uid_validity, mb.uid_next, mb.read_only), (Some(3), Some(uid(99)), Some(uid(8)), Some(true)));

    let q = Vec1::try_from(vec![SearchKey::Since(day("2024-01-01")), SearchKey::Before(day("2024-03-01"))]).unwrap();
    let ids = s.search(q, ImapMessageSearchOptions { uid: true }).await.unwrap().data;
    assert_eq!(ids, [uid(7), uid(9)]);

    let set = SequenceSet::try_from("7").unwrap();
    let out = s.fetch(set, meta_items(), ImapMessageFetchOptions { uid: true, ..Default::default() }).await.unwrap();
    assert!(out.partial.is_empty() && out.skipped.is_empty());
    assert!(!out.data.contains_key(&uid(7)), "map key is the sequence number, not the UID");
    let items = &out.data[&uid(1)];
    assert!(items.as_ref().iter().any(|i| matches!(i, MessageDataItem::Uid(u) if *u == uid(7))));
    assert!(items.as_ref().iter().any(|i| matches!(i, MessageDataItem::InternalDate(d) if d.as_ref().to_rfc3339() == "2024-02-01T10:11:12+03:00")));
    assert!(items.as_ref().iter().any(|i| matches!(i, MessageDataItem::Envelope(e) if e.message_id.0.as_ref().unwrap().as_ref() == b"<a@b>")));

    let mut sink = Vec::new();
    assert_eq!(s.fetch_body(uid(7), 100 << 20, &mut sink).await.unwrap(), MIME.len() as u64);
    assert_eq!(sink, MIME, "bytes must be identical");

    let date = DateTime::parse_from_rfc3339("2024-02-01T10:11:12+03:00").unwrap().try_into().unwrap();
    let opts = ImapMessageAppendOptions { flags: vec![Flag::Seen, Flag::Flagged], date: Some(date), non_sync: false };
    let (exists, appenduid) = s.append_from(Mailbox::Inbox, MIME.len() as u32, opts, &mut &MIME[..]).await.unwrap();
    assert_eq!((exists, appenduid), (Some(5), Some((99, 8))));
    assert_eq!(h.await.unwrap().last().unwrap(), MIME);
}

#[tokio::test]
async fn xoauth2_refused() {
    let (io, h) = scripted("* OK [CAPABILITY IMAP4rev1] hi\r\n", vec![
        Cmd("AUTHENTICATE XOAUTH2", b"+ \r\n".to_vec()),
        Cmd("dXNlcj11AWF1dGg9QmVhcmVyIHQBAQ==", b"+ eyJzdGF0dXMiOiI0MDEifQ==\r\n".to_vec()),
        Cmd("\r\n", b"* 0 EXISTS\r\n".to_vec()),
    ]);
    let mut c = Imap::new(io, 1 << 20);
    c.greeting().await.unwrap();
    let r = c.auth_xoauth2("u", "t", Default::default()).await;
    h.await.unwrap();
    println!("io-imap | xoauth2 refused then socket closed | {r:?}");
    assert!(r.is_err());
}

#[tokio::test]
async fn malformed_lines_report() {
    for (name, bad) in [
        ("raw 8-bit in ENVELOPE", &b"* 1 FETCH (UID 7 ENVELOPE (NIL \"caf\xe9\" NIL NIL NIL NIL NIL NIL NIL \"<a@b>\"))"[..]),
        ("short ENVELOPE", &b"* 1 FETCH (UID 7 ENVELOPE (NIL \"x\"))"[..]),
        ("bad INTERNALDATE", &b"* 1 FETCH (UID 7 INTERNALDATE \"nonsense\")"[..]),
        ("empty BODYSTRUCTURE", &b"* 1 FETCH (UID 7 BODYSTRUCTURE ())"[..]),
        ("unknown untagged", &b"* XWEIRD 1 2 3"[..]),
        ("ESEARCH", &b"* ESEARCH (TAG \"A2\") UID ALL 1:3"[..]),
    ] {
        let mut reply = bad.to_vec();
        reply.extend_from_slice(b"\r\n{tag} OK done\r\n");
        let (io, h) = scripted(HI, vec![
            Cmd("LOGIN", b"{tag} OK in\r\n".to_vec()),
            Cmd("FETCH", reply),
            Cmd("NOOP", b"{tag} OK done\r\n".to_vec()),
        ]);
        let mut s = login(io).await;
        let r = s.fetch(SequenceSet::try_from("7").unwrap(), meta_items(), ImapMessageFetchOptions { uid: true, ..Default::default() }).await;
        let r = r.map(|o| (o.data.len(), format!("skipped={} partial={}", o.skipped.len(), o.partial.len())));
        let n = s.noop().await.map(|_| ());
        println!("io-imap | {name} | fetch={r:?} | next command={n:?}");
        assert!(n.is_ok());
        h.await.unwrap();
    }
}

#[tokio::test]
async fn silent_failure_report() {
    for (name, reply) in [
        ("tagged NO", &b"{tag} NO [SERVERBUG] try later\r\n"[..]),
        ("BYE then close", &b"* BYE shutting down\r\n"[..]),
        ("close with no answer", &b""[..]),
    ] {
        for what in ["uid_fetch", "fetch_body", "uid_search", "list", "examine", "noop"] {
            let (io, h) = scripted(HI, vec![Cmd("LOGIN", b"{tag} OK in\r\n".to_vec()), Cmd("", reply.to_vec())]);
            let mut s = login(io).await;
            let set = SequenceSet::try_from("7").unwrap();
            let r: Result<usize, _> = match what {
                "uid_fetch" => s.fetch(set, meta_items(), ImapMessageFetchOptions { uid: true, ..Default::default() }).await.map(|o| o.data.len()),
                "fetch_body" => s.fetch_body(uid(7), 1 << 20, &mut Vec::new()).await.map(|n| n as usize),
                "uid_search" => s.search(Vec1::from(SearchKey::All), ImapMessageSearchOptions { uid: true }).await.map(|o| o.data.len()),
                "list" => s.list(Mailbox::Inbox, ListMailbox::try_from("*").unwrap()).await.map(|o| o.data.len()),
                "examine" => s.examine(Mailbox::Inbox, Default::default()).await.map(|_| 0),
                _ => s.noop().await.map(|_| 0),
            };
            h.await.unwrap();
            let e = r.expect_err("must be an error");
            println!("io-imap | {name} | {what} | {e} | lost={}", e.is_connection_lost());
        }
    }
}

#[tokio::test]
async fn missing_uid_and_short_body() {
    let (io, _h) = scripted(HI, vec![
        Cmd("LOGIN", b"{tag} OK in\r\n".to_vec()),
        Cmd("BODY.PEEK[]", b"{tag} OK done\r\n".to_vec()),
        Cmd("BODY.PEEK[]", b"* 1 FETCH (UID 7 BODY[] {100}\r\nonly this".to_vec()),
    ]);
    let mut s = login(io).await;
    assert_eq!(s.fetch_body(uid(5), 1 << 20, &mut Vec::new()).await.unwrap(), 0);
    let e = s.fetch_body(uid(7), 1 << 20, &mut Vec::new()).await.unwrap_err();
    println!("io-imap | body cut short | {e} | lost={}", e.is_connection_lost());
}
