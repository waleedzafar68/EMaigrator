mod common;
use common::{Step, Step::*, scripted};
use live::{env, imap::Imap, imap::describe, imap::workmail_host, seed};
use io_imap::client::ImapClientAsync;
use mail_parser::MessageParser;
use std::process::Command;
use tokio::io::DuplexStream;

#[test]
fn seed_is_fixed() {
    let (s, again) = (seed::seed(), seed::seed());
    assert_eq!(s.len(), 12);
    assert!(s.iter().zip(&again).all(|(a, b)| a.mime == b.mime));

    let table: Vec<_> = s.iter().map(|m| (m.folder.join("/"), m.internal_date, m.flags)).collect();
    let want = [
        ("", "01-Feb-2024 10:11:12 +0300", r"\Seen \Flagged"),
        ("", "09-Jan-2026 23:30:00 -0800", r"\Answered"),
        ("", "02-Feb-2024 08:00:00 +0000", ""),
        ("", "03-Feb-2024 08:00:00 +0000", ""),
        ("", "04-Feb-2024 08:00:00 +0000", ""),
        ("", "05-Feb-2024 08:00:00 +0000", r"\Draft"),
        ("", "06-Feb-2024 08:00:00 +0000", r"\Seen"),
        ("", "07-Feb-2024 08:00:00 +0000", ""),
        ("", "08-Feb-2024 08:00:00 +0000", ""),
        ("", "10-Feb-2024 08:00:00 +0000", ""),
        ("Projects/2024/Q1", "11-Feb-2024 08:00:00 +0000", ""),
        ("Grüße", "12-Feb-2024 08:00:00 +0000", ""),
    ];
    assert_eq!(table, want.map(|(f, d, g)| (f.to_owned(), d, g)));

    let parsed: Vec<_> = s.iter().map(|m| MessageParser::new().parse(&m.mime).unwrap()).collect();
    for (i, (m, p)) in s.iter().zip(&parsed).enumerate() {
        let id = (i != 2).then(|| format!("live-{:02}@example.com", if i == 4 { 4 } else { i + 1 }));
        assert_eq!(p.message_id(), id.as_deref(), "number {}", i + 1);
        assert_eq!(m.message_id.map(|v| v.trim_matches(['<', '>'])), id.as_deref());
        assert_eq!(p.headers().get("date").unwrap().raw_value().trim_ascii(), b"Wed, 31 Jan 2024 22:00:00 +0000");
        let lf = m.mime.iter().enumerate().any(|(n, &b)| b == b'\n' && (n == 0 || m.mime[n - 1] != b'\r'));
        assert!(!lf, "number {} has a bare LF", i + 1);
    }
    assert!(!String::from_utf8_lossy(&s[2].mime).contains("Message-ID"));
    assert_eq!(parsed[3].body_text(0).unwrap().trim(), "first");
    assert_eq!(parsed[4].body_text(0).unwrap().trim(), "second");
    let big = parsed[6].attachments().next().unwrap();
    assert_eq!((big.attachment_name(), big.decoded().len()), (Some("big.bin"), 5_000_000));
    assert!(parsed[7].attachments().next().unwrap().nested().is_some(), "number 8 holds a message");
    assert!(s[8].mime.windows(16).any(|w| w == b"multipart/signed"));
    assert!(s[9].mime.windows(2).any(|w| w == [0xC3, 0xBC]));
    assert!(String::from_utf8_lossy(&s[9].mime).contains("Content-Transfer-Encoding: 8bit"));
}

fn bare(bin: &str) -> (Option<i32>, String) {
    let o = Command::new(bin).env_clear().output().unwrap();
    (o.status.code(), String::from_utf8(o.stderr).unwrap())
}

#[test]
fn missing_variable_is_named() {
    let (code, err) = bare(env!("CARGO_BIN_EXE_access"));
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("LIVE_GRAPH_TENANT_ID"), "{err}");
}

#[test]
fn seed_needs_the_test_mailbox_flag() {
    let (code, err) = bare(env!("CARGO_BIN_EXE_seed"));
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("--test-mailbox"), "{err}");
}

#[test]
fn only_workmail_regions_get_a_password() {
    assert_eq!(workmail_host("eu-west-1").as_deref(), Some("imap.mail.eu-west-1.awsapps.com"));
    assert_eq!(workmail_host("attacker.example.com/x"), None);
}

#[test]
fn live_values_are_hidden_in_errors() {
    // SAFETY: no other test in this program reads or writes the environment of this process.
    unsafe { std::env::set_var("LIVE_WORKMAIL_ACCOUNT", "box@example.com") };
    assert_eq!(env::hide("no such user box@example.com."), "no such user <LIVE_WORKMAIL_ACCOUNT>.");
    assert_eq!(env::hide("NO no such user BOX@Example.COM"), "NO no such user <LIVE_WORKMAIL_ACCOUNT>");
    // an address and an id that are in no variable
    assert_eq!(
        env::hide("'other.one@test.example.org' (request 0F8FAD5B-d9cb-469f-a165-70867728950e)."),
        "'<address>' (request <id>)."
    );
    // a value that is part of its own placeholder must not be found in it again
    unsafe { std::env::set_var("LIVE_EXPORT_BUCKET", "export") };
    assert_eq!(env::hide("no export here, no EXPORT"), "no <LIVE_EXPORT_BUCKET> here, no <LIVE_EXPORT_BUCKET>");
}

#[tokio::test]
async fn an_imap_refusal_is_told_without_the_server_text() {
    for (reply, want) in [
        ("{tag} NO [AUTHENTICATIONFAILED] no such user box@test.example.org\r\n", "IMAP LOGIN NO [AUTHENTICATIONFAILED]"),
        ("{tag} BAD what is box\r\n", "IMAP LOGIN BAD"),
        ("* BYE go away box\r\n", "IMAP LOGIN BYE"),
    ] {
        let (mut c, h) = session(vec![Cmd("LOGIN", reply.into())]).await;
        let e = c.login("box", "secret", Default::default()).await.unwrap_err();
        assert_eq!(describe(&e), want);
        drop(c);
        h.await.unwrap();
    }
}

async fn session(steps: Vec<Step>) -> (Imap<DuplexStream>, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
    let (io, h) = scripted("* OK [CAPABILITY IMAP4rev1 UIDPLUS] ready\r\n", steps);
    let mut c = Imap::new(io, 1 << 20);
    c.greeting().await.unwrap();
    (c, h)
}

#[tokio::test]
async fn place_stops_when_the_folder_is_there() {
    let (mut c, h) = session(vec![
        Cmd("LIST \"\" \"\"", b"* LIST (\\Noselect) \"/\" \"\"\r\n{tag} OK done\r\n".to_vec()),
        Cmd("LIST \"\" \"emaigrator-live\"", b"* LIST () \"/\" emaigrator-live\r\n{tag} OK done\r\n".to_vec()),
    ])
    .await;
    let e = seed::place(&mut c).await.unwrap_err();
    assert!(e.to_string().contains("already there"), "{e}");
    drop(c);
    assert_eq!(h.await.unwrap().len(), 2, "nothing was created or appended");
}

#[tokio::test]
async fn place_creates_the_tree_and_appends_every_message() {
    let ok = || b"{tag} OK done\r\n".to_vec();
    let mut steps = vec![
        Cmd("LIST \"\" \"\"", b"* LIST (\\Noselect) \"/\" \"\"\r\n{tag} OK done\r\n".to_vec()),
        Cmd("LIST", ok()),
    ];
    for f in ["", "/Gr&APwA3w-e", "/Projects", "/Projects/2024", "/Projects/2024/Q1"] {
        let line: &'static str = format!("CREATE emaigrator-live{f}\r\n").leak();
        steps.push(Cmd(line, ok()));
    }
    let seeds = seed::seed();
    for m in &seeds {
        steps.push(Cmd("APPEND emaigrator-live", b"+ go\r\n".to_vec()));
        steps.push(Literal(m.mime.len(), ok()));
    }
    let before = steps.len() - 2 * seeds.len();
    let (mut c, h) = session(steps).await;
    seed::place(&mut c).await.unwrap();
    drop(c);
    let seen = h.await.unwrap();
    let appends: Vec<_> = seen[before..].chunks(2).collect();
    assert_eq!(appends.len(), 12);
    for (i, (m, sent)) in seeds.iter().zip(appends).enumerate() {
        let folder: String = m.folder.iter().map(|f| format!("/{}", if *f == "Grüße" { "Gr&APwA3w-e" } else { f })).collect();
        let flags = if m.flags.is_empty() { String::new() } else { format!("({}) ", m.flags) };
        let want = format!("APPEND emaigrator-live{folder} {flags}\"{}\" {{{}}}\r\n", m.internal_date, m.mime.len());
        let line = String::from_utf8_lossy(&sent[0]);
        assert!(line.ends_with(&want), "number {}: {line:?} is not {want:?}", i + 1);
        assert!(sent[1] == m.mime, "number {}: other bytes", i + 1);
    }
}

#[tokio::test]
async fn place_stops_on_a_folder_list_it_cannot_read() {
    let (mut c, h) = session(vec![
        Cmd("LIST \"\" \"\"", b"* LIST (\\Noselect) \"/\" \"\"\r\n{tag} OK done\r\n".to_vec()),
        Cmd("LIST \"\" \"emaigrator-live\"", b"* LIST () \"/\" emaigrator-live trailing junk\r\n{tag} OK done\r\n".to_vec()),
    ])
    .await;
    let e = seed::place(&mut c).await.unwrap_err();
    assert!(e.to_string().contains("cannot be read"), "{e}");
    drop(c);
    h.await.unwrap();
}

#[tokio::test]
async fn a_stop_half_way_names_the_message_and_the_clean_up() {
    let ok = || b"{tag} OK done\r\n".to_vec();
    let mut steps = vec![
        Cmd("LIST \"\" \"\"", b"* LIST (\\Noselect) \"/\" \"\"\r\n{tag} OK done\r\n".to_vec()),
        Cmd("LIST", ok()),
    ];
    steps.extend((0..5).map(|_| Cmd("CREATE", ok())));
    steps.push(Cmd("APPEND", b"+ go\r\n".to_vec()));
    steps.push(Literal(seed::seed()[0].mime.len(), ok()));
    steps.push(Cmd("APPEND", b"{tag} NO [OVERQUOTA] box@test.example.org is full\r\n".to_vec()));
    let (mut c, h) = session(steps).await;
    let e = seed::place(&mut c).await.unwrap_err().to_string();
    assert!(e.contains("message 2") && e.contains("emaigrator-live by hand") && e.contains("IMAP APPEND NO [OVERQUOTA]"), "{e}");
    assert!(!e.contains("box@"), "{e}");
    drop(c);
    h.await.unwrap();
}

#[tokio::test]
async fn counts_compares_the_four_folders() {
    for (top, good) in [(10, true), (9, false)] {
        let status = |n: u32| format!("* STATUS x (MESSAGES {n})\r\n{{tag}} OK done\r\n").into_bytes();
        let (mut c, h) = session(vec![
            Cmd("LIST \"\" \"\"", b"* LIST (\\Noselect) \"/\" \"\"\r\n{tag} OK done\r\n".to_vec()),
            Cmd("STATUS emaigrator-live (MESSAGES)", status(top)),
            Cmd("STATUS emaigrator-live/Projects (MESSAGES)", status(0)),
            Cmd("STATUS emaigrator-live/Projects/2024/Q1 (MESSAGES)", status(1)),
            Cmd("STATUS emaigrator-live/Gr&APwA3w-e (MESSAGES)", status(1)),
        ])
        .await;
        let r = seed::counts(&mut c).await;
        assert_eq!(r.is_ok(), good, "{:?}", r.map_err(|e| e.to_string()));
        drop(c);
        h.await.unwrap();
    }
}
