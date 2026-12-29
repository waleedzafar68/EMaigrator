//! The fake IMAP server must behave like a real one. A plain client against it, that sends and
//! reads lines.
#![allow(clippy::unwrap_used)]

use std::{sync::Arc, time::Duration};

use emaigrator_testkit::{FakeImap, Fault, message};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::Instant,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    },
};

const USER: &str = "user@old.example.com";
const PASSWORD: &str = "a \"strange\\ pass";
/// Base64 of NUL, the address, NUL, the password.
const PLAIN: &str = "AHVzZXJAb2xkLmV4YW1wbGUuY29tAGEgInN0cmFuZ2VcIHBhc3M=";

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

struct Client(BufReader<Box<dyn Stream>>);

async fn tls(fake: &FakeImap, tcp: impl Stream + 'static) -> Client {
    let mut roots = RootCertStore::empty();
    for certificate in CertificateDer::pem_file_iter(fake.ca_file()).unwrap() {
        roots.add(certificate.unwrap()).unwrap();
    }
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from("localhost").unwrap();
    let stream = TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .unwrap();
    Client(BufReader::new(Box::new(stream)))
}

impl Client {
    async fn send(&mut self, bytes: &str) {
        self.0.write_all(bytes.as_bytes()).await.unwrap();
        self.0.flush().await.unwrap();
    }

    /// One line, a literal in it included. Empty when the server is gone.
    async fn line(&mut self) -> String {
        let mut all = Vec::new();
        loop {
            // A server that vanishes inside TLS is an error, and the same to us.
            if self.0.read_until(b'\n', &mut all).await.unwrap_or(0) == 0 {
                return String::new();
            }
            let text = String::from_utf8_lossy(&all).into_owned();
            let Some((_, length)) = text
                .strip_suffix("}\r\n")
                .and_then(|text| text.rsplit_once('{'))
            else {
                return text.trim_end().to_owned();
            };
            let at = all.len();
            all.resize(at + length.parse::<usize>().unwrap(), 0);
            self.0.read_exact(&mut all[at..]).await.unwrap();
        }
    }

    /// Sends one command and reads up to its answer. The last line has no tag.
    async fn ask(&mut self, command: &str) -> Vec<String> {
        self.send(&format!("t1 {command}\r\n")).await;
        let mut lines = Vec::new();
        loop {
            let line = self.line().await;
            if line.is_empty() {
                return lines;
            }
            if let Some(last) = line.strip_prefix("t1 ") {
                lines.push(last.to_owned());
                return lines;
            }
            lines.push(line);
        }
    }

    async fn ok(&mut self, command: &str) -> Vec<String> {
        let mut lines = self.ask(command).await;
        let last = lines.pop().unwrap_or_default();
        assert!(last.starts_with("OK"), "{command}: {last}");
        lines
    }
}

async fn start() -> FakeImap {
    let fake = FakeImap::start('/').await;
    fake.add_user(USER, PASSWORD);
    fake
}

async fn connect(fake: &FakeImap) -> Client {
    let tcp = TcpStream::connect(("127.0.0.1", fake.port()))
        .await
        .unwrap();
    let mut client = tls(fake, tcp).await;
    assert!(client.line().await.starts_with("* OK [CAPABILITY "));
    client
}

async fn signed_in(fake: &FakeImap) -> Client {
    let mut client = connect(fake).await;
    client.ok(&format!("AUTHENTICATE PLAIN {PLAIN}")).await;
    client
}

async fn in_inbox(fake: &FakeImap) -> Client {
    let mut client = signed_in(fake).await;
    client.ok("EXAMINE INBOX").await;
    client
}

fn append(fake: &FakeImap, date: &str, flags: &str) {
    let mime = message(Some("<a@example.com>"), "s", "marker", &[]);
    fake.append(USER, "INBOX", flags, date, &mime);
}

#[tokio::test]
async fn each_way_to_sign_in_works_once_and_no_password_is_kept() {
    let fake = start().await;
    signed_in(&fake).await;

    let mut two_steps = connect(&fake).await;
    two_steps.send("a AUTHENTICATE PLAIN\r\n").await;
    assert_eq!(two_steps.line().await, "+");
    two_steps.send(&format!("{PLAIN}\r\n")).await;
    assert!(two_steps.line().await.starts_with("a OK"));

    let mut quoted = connect(&fake).await;
    quoted
        .ok(&format!("LOGIN {USER} \"a \\\"strange\\\\ pass\""))
        .await;

    let mut literal = connect(&fake).await;
    literal
        .send(&format!("a LOGIN {USER} {{{}}}\r\n", PASSWORD.len()))
        .await;
    assert!(literal.line().await.starts_with('+'));
    literal.send(&format!("{PASSWORD}\r\n")).await;
    assert!(literal.line().await.starts_with("a OK"));

    let mut wrong = connect(&fake).await;
    let answer = wrong.ask(&format!("LOGIN {USER} nope")).await;
    assert!(answer[0].starts_with("NO [AUTHENTICATIONFAILED]"));
    assert!(wrong.ask("LIST \"\" \"*\"").await[0].starts_with("BAD"));

    let commands = fake.commands();
    assert_eq!(
        commands,
        [
            "AUTHENTICATE PLAIN",
            "AUTHENTICATE PLAIN",
            "LOGIN",
            "LOGIN",
            "LOGIN",
            "LIST \"\" \"*\""
        ]
    );
}

#[tokio::test]
async fn starttls_comes_before_the_sign_in() {
    let fake = start().await;
    let tcp = TcpStream::connect(("127.0.0.1", fake.starttls_port()))
        .await
        .unwrap();
    let mut plain = BufReader::new(tcp);
    let mut line = String::new();
    plain.read_line(&mut line).await.unwrap();
    assert!(line.contains("STARTTLS") && line.contains("LOGINDISABLED") && !line.contains("AUTH="));
    plain
        .write_all(format!("a LOGIN {USER} x\r\nb STARTTLS\r\n").as_bytes())
        .await
        .unwrap();
    line.clear();
    plain.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("a BAD"), "{line}");
    line.clear();
    plain.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("b OK"), "{line}");

    // No second greeting: the client speaks first.
    let mut client = tls(&fake, plain.into_inner()).await;
    let capability = client.ok("CAPABILITY").await;
    assert!(capability[0].contains("AUTH=PLAIN") && !capability[0].contains("STARTTLS"));
    client.ok(&format!("AUTHENTICATE PLAIN {PLAIN}")).await;
    client.ok("NOOP").await;
    let bye = client.ok("LOGOUT").await;
    assert!(bye[0].starts_with("* BYE"));
    assert_eq!(client.line().await, "");
}

#[tokio::test]
async fn since_and_before_compare_the_day_of_the_message_itself() {
    let fake = start().await;
    append(&fake, "09-Jan-2026 23:30:00 -0800", ""); // 10 January in UTC
    append(&fake, "11-Jan-2026 01:00:00 +0200", ""); // 10 January in UTC
    let mut client = in_inbox(&fake).await;
    let all = client.ok("UID SEARCH ALL").await;
    let uids: Vec<_> = all[0]
        .strip_prefix("* SEARCH ")
        .unwrap()
        .split(' ')
        .collect();
    let [first, second] = uids[..] else { panic!() };
    for (keys, found) in [
        ("SINCE 10-Jan-2026", format!("* SEARCH {second}")),
        ("SINCE \"11-Jan-2026\"", format!("* SEARCH {second}")),
        ("BEFORE 10-Jan-2026", format!("* SEARCH {first}")),
        ("BEFORE 11-Jan-2026", format!("* SEARCH {first}")),
        ("SINCE 12-Jan-2026", "* SEARCH".to_owned()),
        ("UID 102:*", format!("* SEARCH {second}")),
        ("UID 1:101,900", format!("* SEARCH {first}")),
    ] {
        assert_eq!(client.ok(&format!("UID SEARCH {keys}")).await, [found]);
    }
    assert!(client.ask("UID SEARCH FROM x").await[0].starts_with("BAD"));
    assert!(client.ask("UID SEARCH UID x").await[0].starts_with("BAD"));
}

#[tokio::test]
async fn a_body_sets_seen_and_a_peek_does_not() {
    let fake = start().await;
    append(&fake, "09-Jan-2026 23:30:00 -0800", "\\Flagged");
    let mut client = in_inbox(&fake).await;
    client.ok("UID FETCH 1:* BODY.PEEK[]").await;
    let flags = client.ok("UID FETCH 1:* (FLAGS)").await;
    assert_eq!(flags, ["* 1 FETCH (UID 101 FLAGS (\\Flagged))"]);
    client.ok("UID FETCH 1:* BODY[]").await;
    let flags = client.ok("UID FETCH 1:* (FLAGS)").await;
    assert_eq!(flags, ["* 1 FETCH (UID 101 FLAGS (\\Flagged \\Seen))"]);
}

#[tokio::test]
async fn a_uid_that_is_gone_answers_ok_with_no_line() {
    let fake = start().await;
    append(&fake, "09-Jan-2026 23:30:00 -0800", "");
    let mut client = in_inbox(&fake).await;
    // The sequence number is not the UID.
    assert_eq!(client.ok("UID FETCH 1 (UID FLAGS)").await, [""; 0]);
    assert_eq!(client.ok("UID FETCH 101 (UID FLAGS)").await.len(), 1);
}

#[tokio::test]
async fn the_bytes_of_a_message_come_unchanged() {
    let fake = start().await;
    let mime = b"Subject: x\r\n\r\n\xc3\xbc \x00 end \r\n";
    fake.append(USER, "INBOX", "", " 9-Jan-2026 23:30:00 -0800", mime);
    let mut client = in_inbox(&fake).await;
    client
        .send("a UID FETCH 101 (RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER] BODY.PEEK[])\r\n")
        .await;
    let expected = [
        b"* 1 FETCH (UID 101 RFC822.SIZE 25 INTERNALDATE \" 9-Jan-2026 23:30:00 -0800\" \
          BODY[HEADER] {14}\r\nSubject: x\r\n\r\n BODY[] {25}\r\n"
            .as_slice(),
        mime,
        b")\r\na OK",
    ]
    .concat();
    let mut got = vec![0; expected.len()];
    client.0.read_exact(&mut got).await.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&got),
        String::from_utf8_lossy(&expected)
    );
}

#[tokio::test]
async fn bodystructure_is_the_real_tree_of_the_message() {
    let fake = start().await;
    let mime = "Content-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n\
        --b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\none\r\ntwo\r\n\
        --b1\r\nContent-Type: application/pdf; name=\"=?utf-8?Q?Gr=C3=BC=C3=9Fe.pdf?=\"\r\n\
        Content-Transfer-Encoding: base64\r\n\r\nSGk=\r\n\
        --b1\r\nContent-Type: application/x\r\nContent-ID: <c1>\r\n\
        Content-Disposition: attachment; filename*=utf-8''Bericht%202026.docx\r\n\r\nabc\r\n\
        --b1\r\nContent-Type: message/rfc822\r\n\r\nSubject: inner\r\n\r\nhi\r\n--b1--\r\n";
    fake.append(
        USER,
        "INBOX",
        "",
        "09-Jan-2026 23:30:00 -0800",
        mime.as_bytes(),
    );
    let mut client = in_inbox(&fake).await;
    assert_eq!(
        client.ok("UID FETCH 101 BODYSTRUCTURE").await,
        ["* 1 FETCH (UID 101 BODYSTRUCTURE (\
          (\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \"7bit\" 8 1 NIL NIL NIL NIL)\
          (\"application\" \"pdf\" (\"name\" \"=?utf-8?Q?Gr=C3=BC=C3=9Fe.pdf?=\") NIL NIL \
          \"base64\" 4 NIL NIL NIL NIL)\
          (\"application\" \"x\" NIL \"<c1>\" NIL \"7bit\" 3 NIL \
          (\"attachment\" (\"filename*\" \"utf-8''Bericht%202026.docx\")) NIL NIL)\
          (\"message\" \"rfc822\" NIL NIL NIL \"7bit\" 20 \
          (NIL \"inner\" NIL NIL NIL NIL NIL NIL NIL NIL) \
          (\"text\" \"plain\" NIL NIL NIL \"7bit\" 2 0 NIL NIL NIL NIL) 2 NIL NIL NIL NIL) \
          \"mixed\" (\"boundary\" \"b1\") NIL NIL NIL))"]
    );
}

#[tokio::test]
async fn an_envelope_holds_the_header_as_it_was_written() {
    let fake = start().await;
    let mime = "Date: Mon, 1 Jan 2024 00:00:00 +0000\r\nFrom: \"A \\\"B\\\" C\" <a@example.com>\r\n\
        To: b@example.com, =?utf-8?Q?J=C3=BCrgen?= <c@example.com>\r\n\
        Subject: =?utf-8?Q?Gr=C3=BC=C3=9Fe?=\r\n =?utf-8?Q?!?=\r\n\
        Message-ID:\r\n <Long@x.example>\r\n\r\nhi\r\n";
    fake.append(
        USER,
        "INBOX",
        "",
        "09-Jan-2026 23:30:00 -0800",
        mime.as_bytes(),
    );
    let mut client = in_inbox(&fake).await;
    let from = "((\"A \\\"B\\\" C\" NIL \"a\" \"example.com\"))";
    assert_eq!(
        client.ok("UID FETCH 101 ENVELOPE").await,
        [format!(
            "* 1 FETCH (UID 101 ENVELOPE (\"Mon, 1 Jan 2024 00:00:00 +0000\" \
             \"=?utf-8?Q?Gr=C3=BC=C3=9Fe?= =?utf-8?Q?!?=\" {from} {from} {from} \
             ((NIL NIL \"b\" \"example.com\")(\"=?utf-8?B?SsO8cmdlbg==?=\" NIL \"c\" \"example.com\")) \
             NIL NIL NIL \"<Long@x.example>\"))"
        )]
    );
}

#[tokio::test]
async fn folder_names_travel_in_modified_utf_7() {
    let fake = start().await;
    fake.add_folder(USER, "Grüße", "\\Sent");
    fake.add_folder(USER, "A & \"B\"", "\\Noselect");
    fake.append(USER, "Grüße", "", "09-Jan-2026 23:30:00 -0800", b"\r\n");
    let mut client = signed_in(&fake).await;
    assert_eq!(
        client.ok("LIST \"\" \"*\"").await,
        [
            "* LIST () \"/\" \"INBOX\"",
            "* LIST (\\Sent) \"/\" \"Gr&APwA3w-e\"",
            "* LIST (\\Noselect) \"/\" \"A &- \\\"B\\\"\"",
        ]
    );
    assert_eq!(
        client.ok("STATUS Gr&APwA3w-e (MESSAGES)").await,
        ["* STATUS \"Gr&APwA3w-e\" (MESSAGES 1)"]
    );
    let refused = client.ask("STATUS \"A &- \\\"B\\\"\" (MESSAGES)").await;
    assert!(refused[0].starts_with("NO"), "{refused:?}");
    let missing = client.ask("EXAMINE nowhere").await;
    assert!(missing[0].starts_with("NO [NONEXISTENT]"), "{missing:?}");
    fake.set_uidvalidity(USER, "Grüße", 77);
    let examined = client.ok("EXAMINE Gr&APwA3w-e").await;
    assert!(examined.contains(&"* 1 EXISTS".to_owned()));
    assert!(
        examined
            .iter()
            .any(|line| line.contains("[UIDVALIDITY 77]"))
    );
}

#[tokio::test]
async fn faults_and_answers_come_in_the_order_given() {
    let fake = start().await;
    fake.answer("NOOP", 2, "NO [UNAVAILABLE] later");
    fake.fault("noop", 1, Fault::Delay(Duration::from_millis(80)));
    fake.answer("UID FETCH", 1, "BAD no");
    let mut client = in_inbox(&fake).await;
    assert_eq!(client.ask("NOOP").await, ["NO [UNAVAILABLE] later"]);
    assert_eq!(client.ask("NOOP").await, ["NO [UNAVAILABLE] later"]);
    let start = Instant::now();
    client.ok("NOOP").await;
    assert!(start.elapsed() >= Duration::from_millis(80));
    // The word must be whole: a search is no fetch.
    client.ok("UID SEARCH ALL").await;
    assert_eq!(client.ask("UID FETCH 1 FLAGS").await, ["BAD no"]);

    fake.answer("NOOP", 1, "BYE");
    assert_eq!(client.ask("NOOP").await, ["* BYE"]);
    let mut client = signed_in(&fake).await;
    fake.fault("*", 1, Fault::DropConnection);
    assert_eq!(client.ask("NOOP").await, [""; 0]);
}

#[tokio::test]
async fn apply_then_drop_does_the_command_and_closes() {
    let fake = start().await;
    append(&fake, "09-Jan-2026 23:30:00 -0800", "");
    let mut client = in_inbox(&fake).await;
    fake.fault("UID FETCH", 1, Fault::ApplyThenDrop);
    assert_eq!(client.ask("UID FETCH 101 BODY[]").await, [""; 0]);
    let mut client = in_inbox(&fake).await;
    let flags = client.ok("UID FETCH 101 FLAGS").await;
    assert_eq!(flags, ["* 1 FETCH (UID 101 FLAGS (\\Seen))"]);
}

#[tokio::test]
async fn what_a_reader_must_not_send_is_refused_and_seen() {
    let fake = start().await;
    let mut client = in_inbox(&fake).await;
    for command in [
        "SELECT INBOX",
        "UID STORE 1 +FLAGS (\\Deleted)",
        "EXPUNGE",
        "ENABLE IMAP4rev2",
    ] {
        assert!(client.ask(command).await[0].starts_with("BAD"));
        assert_eq!(fake.commands().last().unwrap(), command);
    }
}

impl Client {
    /// `APPEND` with its message in a literal. Returns the answer, after the server has asked for the message or refused it.
    async fn append(&mut self, words: &str, mime: &str) -> Vec<String> {
        self.send(&format!("t1 APPEND {words} {{{}}}\r\n", mime.len()))
            .await;
        let first = self.line().await;
        if let Some(refused) = first.strip_prefix("t1 ") {
            return vec![refused.to_owned()];
        }
        assert!(first.starts_with('+'), "{first}");
        self.send(&format!("{mime}\r\n")).await;
        let mut lines = vec![self.line().await];
        while !lines.last().unwrap().starts_with("t1 ") {
            lines.push(self.line().await);
        }
        let last = lines.pop().unwrap();
        lines.push(last["t1 ".len()..].to_owned());
        lines
    }
}

/// RFC 3501 section 6.3.11 and RFC 4315 section 3.
#[tokio::test]
async fn append_keeps_the_bytes_the_flags_and_the_date() {
    let fake = start().await;
    let mut client = signed_in(&fake).await;
    let mime = "Subject: {5}\r\n\r\nt1 NOOP\r\n.\r\n";
    let words = "INBOX (\\Seen \\Flagged) \"24-Dec-2025 18:30:00 +0000\"";
    let done = client.append(words, mime).await;
    assert_eq!(done, ["OK [APPENDUID 1700000001 101] done"]);
    let there = &fake.messages(USER, "INBOX")[0];
    assert_eq!(there.mime, mime.as_bytes());
    assert_eq!(there.flags, ["\\Seen", "\\Flagged"]);
    assert_eq!(there.internal_date, "24-Dec-2025 18:30:00 +0000");
    // Of an open folder the client hears that it grew.
    client.ok("EXAMINE INBOX").await;
    fake.without("UIDPLUS");
    let done = client.append("INBOX", mime).await;
    assert_eq!(done, ["* 2 EXISTS", "OK done"]);

    // Only the server says `\Recent`, and a message holds no NUL.
    let refused = client.append("INBOX (\\Recent)", mime).await;
    assert!(refused[0].starts_with("BAD"), "{refused:?}");
    let refused = client.append("INBOX", "a\0b").await;
    assert!(refused[0].starts_with("NO"), "{refused:?}");
    // Without a literal: the server has not asked for one.
    let refused = client.append("Nowhere", mime).await;
    assert!(refused[0].starts_with("NO [TRYCREATE]"), "{refused:?}");
    client
        .send(&format!("t1 APPEND INBOX {{{}}}\r\n", 1 << 30))
        .await;
    assert!(client.line().await.starts_with("t1 NO [TOOBIG]"));
    assert_eq!(fake.messages(USER, "INBOX").len(), 2);
    // A number is never given twice.
    fake.remove(USER, "INBOX", 102);
    client.append("INBOX", mime).await;
    assert_eq!(fake.messages(USER, "INBOX")[1].uid, 103);
}

/// RFC 3501 sections 6.3.3 and 6.3.4, RFC 5530 section 3.
#[tokio::test]
async fn folders_are_made_below_their_parent_and_only_once() {
    let fake = start().await;
    let mut client = signed_in(&fake).await;
    let mut ask = async |command: &str| client.ask(command).await.pop().unwrap();
    assert!(ask("CREATE Work/2026").await.starts_with("NO"));
    assert_eq!(ask("CREATE Work").await, "OK done");
    assert_eq!(ask("CREATE Work/2026").await, "OK done");
    assert_eq!(ask("CREATE \"Gr&APwA3w-e\"").await, "OK done");
    assert!(ask("CREATE Work").await.starts_with("NO [ALREADYEXISTS]"));
    // INBOX is one folder in any letter case, and no other name is.
    assert!(ask("CREATE inbox").await.starts_with("NO [ALREADYEXISTS]"));
    assert_eq!(ask("CREATE work").await, "OK done");
    assert!(ask("CREATE \"a*b\"").await.starts_with("NO [CANNOT]"));
    let all = ["INBOX", "Work", "Work/2026", "Grüße", "work"];
    assert_eq!(fake.folders(USER), all);
    assert_eq!(ask("DELETE work").await, "OK done");
    assert!(ask("DELETE INBOX").await.starts_with("NO"));
    assert!(ask("DELETE work").await.starts_with("NO [NONEXISTENT]"));
    assert!(ask("SUBSCRIBE work").await.starts_with("NO [NONEXISTENT]"));
    assert_eq!(ask("SUBSCRIBE Work").await, "OK done");
    assert_eq!(fake.folders(USER), &all[..4]);
}

/// RFC 2342, and what a server without levels says of its separator.
#[tokio::test]
async fn a_prefix_and_no_separator_are_told() {
    let fake = FakeImap::start('.').await;
    fake.add_user(USER, PASSWORD);
    fake.set_prefix("INBOX.");
    let mut client = signed_in(&fake).await;
    let told = client.ok("NAMESPACE").await;
    assert!(
        told[0].starts_with("* NAMESPACE ((\"INBOX.\" \".\")("),
        "{told:?}"
    );
    assert!(client.ask("CREATE Work").await[0].starts_with("NO"));
    client.ok("CREATE INBOX.Work").await;
    fake.without("NAMESPACE");
    assert!(client.ask("NAMESPACE").await[0].starts_with("BAD"));

    let flat = FakeImap::start('\0').await;
    flat.add_user(USER, PASSWORD);
    let mut client = signed_in(&flat).await;
    client.ok("CREATE a/b").await;
    let all = client.ok("LIST \"\" \"*\"").await;
    assert_eq!(all, ["* LIST () NIL \"INBOX\"", "* LIST () NIL \"a/b\""]);
}

/// RFC 3501 section 6.4.4: a part of the header is enough, in any letter case.
#[tokio::test]
async fn a_header_search_finds_parts_of_words() {
    let fake = start().await;
    for id in ["<a1@example.com>", "<xa1@example.com>", "<b1@example.com>"] {
        let mime = message(Some(id), "s", "<a1@example.com>", &[]);
        fake.append(USER, "INBOX", "", "09-Jan-2026 23:30:00 -0800", &mime);
    }
    let mut client = in_inbox(&fake).await;
    let found = client.ok("UID SEARCH HEADER message-id \"A1@example.com\"");
    assert_eq!(found.await, ["* SEARCH 101 102"]);
    // The range with the last number in it, also when the first one is beyond it.
    assert_eq!(
        client.ok("UID SEARCH UID 200:*").await,
        ["* SEARCH 103"],
        "RFC 3501 section 9, seq-range"
    );
    let next = client.ok("STATUS INBOX (UIDNEXT UIDVALIDITY)").await;
    let next = &next[0];
    assert!(next.ends_with("(UIDNEXT 104 UIDVALIDITY 1700000001)"));
    // A server with an index that does not have this header.
    fake.find_no_headers();
    let found = client.ok("UID SEARCH HEADER message-id \"A1@example.com\"");
    assert_eq!(found.await, ["* SEARCH"]);
    assert_eq!(client.ok("UID SEARCH UID 103").await, ["* SEARCH 103"]);
}

#[tokio::test]
async fn a_server_tells_what_it_can_do_after_the_sign_in() {
    let fake = start().await;
    fake.without("SPECIAL-USE");
    fake.add_folder(USER, "Gesendet", "\\Sent");
    let mut client = connect(&fake).await;
    let before = client.ok("CAPABILITY").await;
    assert_eq!(before, ["* CAPABILITY IMAP4rev1 SASL-IR AUTH=PLAIN"]);
    client.ok(&format!("AUTHENTICATE PLAIN {PLAIN}")).await;
    let after = client.ok("CAPABILITY").await;
    assert_eq!(after, ["* CAPABILITY IMAP4rev1 NAMESPACE UIDPLUS"]);
    let all = client.ok("LIST \"\" \"*\"").await;
    assert_eq!(all[1], "* LIST () \"/\" \"Gesendet\"");
}
