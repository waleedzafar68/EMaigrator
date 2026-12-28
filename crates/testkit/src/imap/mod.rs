//! An IMAP server on two local ports, one with TLS from the start and one with STARTTLS. It holds
//! only what a reader needs. What it does not know, it refuses with `BAD`.

mod wire;

use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use time::{
    Date, Duration, OffsetDateTime, format_description::BorrowedFormatItem,
    macros::format_description,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer},
};
use uuid::Uuid;

use crate::Fault;

const DATE_TIME: &[BorrowedFormatItem<'_>] = format_description!(
    "[day]-[month repr:short]-[year] [hour]:[minute]:[second] [offset_hour sign:mandatory][offset_minute]"
);
const DATE: &[BorrowedFormatItem<'_>] =
    format_description!("[day padding:none]-[month repr:short]-[year]");
/// The first UID of a folder. Not 1, so that a sequence number never passes for a UID.
const FIRST_UID: u32 = 101;

pub struct FakeImap {
    shared: Arc<Shared>,
    port: u16,
    starttls_port: u16,
    ca_file: PathBuf,
}

struct Shared {
    separator: char,
    state: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    users: HashMap<String, User>,
    log: Vec<String>,
    /// Pattern, how many are left, what happens.
    planned: Vec<(String, usize, Act)>,
}

struct User {
    password: String,
    folders: Vec<Folder>,
}

struct Folder {
    name: String,
    attributes: String,
    uidvalidity: u32,
    mails: Vec<Mail>,
}

struct Mail {
    uid: u32,
    flags: Vec<String>,
    internal_date: String,
    /// The day in the offset of `internal_date`.
    day: Date,
    mime: Vec<u8>,
}

#[derive(Clone)]
enum Act {
    Fault(Fault),
    Answer(String),
}

/// A test that names what is not there must fail, not pass on an empty answer.
#[expect(
    clippy::panic,
    reason = "a fake that is used wrongly must fail the test"
)]
fn sure<T>(found: Option<T>, what: &str) -> T {
    found.unwrap_or_else(|| panic!("FakeImap: {what}"))
}

impl User {
    fn folder(&mut self, name: &str) -> Option<&mut Folder> {
        self.folders.iter_mut().find(|folder| {
            folder.name == name || (folder.is_inbox() && name.eq_ignore_ascii_case("INBOX"))
        })
    }
}

impl Folder {
    fn new(name: &str, attributes: &str) -> Self {
        Self {
            name: name.to_owned(),
            attributes: attributes.to_owned(),
            uidvalidity: 1_700_000_001,
            mails: Vec::new(),
        }
    }

    fn is_inbox(&self) -> bool {
        self.name.eq_ignore_ascii_case("INBOX")
    }

    fn next_uid(&self) -> u32 {
        self.mails.last().map_or(FIRST_UID, |mail| mail.uid + 1)
    }

    fn selectable(&self) -> bool {
        let attributes = self.attributes.to_lowercase();
        !attributes.contains("\\noselect") && !attributes.contains("\\nonexistent")
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes a command and takes the next plan for it.
    fn note(&self, line: &str) -> Option<Act> {
        let mut state = self.lock();
        state.log.push(line.to_owned());
        let (_, times, act) = state
            .planned
            .iter_mut()
            .find(|(pattern, times, _)| *times > 0 && matches(pattern, line))?;
        *times -= 1;
        Some(act.clone())
    }
}

fn matches(pattern: &str, line: &str) -> bool {
    pattern == "*"
        || line
            .get(..pattern.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(pattern))
            && matches!(line.as_bytes().get(pattern.len()), None | Some(b' '))
}

/// The file of a test authority and a certificate of it for `host`, made anew for each server.
pub(crate) fn certificate(
    host: &str,
) -> Result<(PathBuf, ServerConfig), Box<dyn std::error::Error>> {
    // Short, because macOS refuses a certificate that is valid for years.
    let valid = |mut params: CertificateParams, name: &str| {
        params.not_before = OffsetDateTime::now_utc() - Duration::days(1);
        params.not_after = OffsetDateTime::now_utc() + Duration::days(30);
        params.distinguished_name.push(DnType::CommonName, name);
        params
    };
    let mut ca = valid(CertificateParams::default(), "EMaigrator test authority");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate()?)?;

    let names = vec![host.to_owned()];
    let mut leaf = valid(CertificateParams::new(names)?, host);
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf.use_authority_key_identifier_extension = true;
    let key = KeyPair::generate()?;
    let leaf = leaf.signed_by(&key, &ca)?;
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )?;
    let ca_file = std::env::temp_dir().join(format!("emaigrator-ca-{}.pem", Uuid::now_v7()));
    std::fs::write(&ca_file, ca.pem())?;
    Ok((ca_file, config))
}

pub(crate) async fn listen() -> (TcpListener, u16) {
    let listener = sure(
        TcpListener::bind("127.0.0.1:0").await.ok(),
        "no local port is free",
    );
    let address = sure(listener.local_addr().ok(), "the port has no address");
    (listener, address.port())
}

impl FakeImap {
    /// # Panics
    /// When it cannot write the certificate, for example on a full disk.
    pub async fn start(separator: char) -> Self {
        Self::start_as("localhost", separator).await
    }

    /// With a certificate for this host. It listens on `localhost` all the same.
    ///
    /// # Panics
    /// As [`FakeImap::start`].
    #[expect(clippy::expect_used, reason = "a test helper")]
    pub async fn start_as(host: &str, separator: char) -> Self {
        let (ca_file, config) = certificate(host).expect("FakeImap: no certificate");
        let shared = Arc::new(Shared {
            separator,
            state: Mutex::default(),
        });
        let tls = TlsAcceptor::from(Arc::new(config));
        let mut ports = [0; 2];
        for (port, starttls) in ports.iter_mut().zip([false, true]) {
            let (listener, number) = listen().await;
            *port = number;
            let (shared, tls) = (shared.clone(), tls.clone());
            tokio::spawn(async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    let (shared, tls) = (shared.clone(), tls.clone());
                    // An error is a client that left.
                    tokio::spawn(async move { serve(&shared, &tls, tcp, starttls).await.ok() });
                }
            });
        }
        let [port, starttls_port] = ports;
        Self {
            shared,
            port,
            starttls_port,
            ca_file,
        }
    }

    /// TLS from the first byte.
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn starttls_port(&self) -> u16 {
        self.starttls_port
    }

    /// The certificate of the test authority, for `imap.extra_ca_file`. Gone with the server.
    pub fn ca_file(&self) -> PathBuf {
        self.ca_file.clone()
    }

    /// With an empty `INBOX`.
    pub fn add_user(&self, user: &str, password: &str) {
        let new = User {
            password: password.to_owned(),
            folders: vec![Folder::new("INBOX", "")],
        };
        self.shared.lock().users.insert(user.to_owned(), new);
    }

    /// `attributes`, for example `\\Noselect` or `\\Sent`. For a folder that is there, they are
    /// changed.
    pub fn add_folder(&self, user: &str, folder: &str, attributes: &str) {
        self.user(user, |user| match user.folder(folder) {
            Some(there) => attributes.clone_into(&mut there.attributes),
            None => user.folders.push(Folder::new(folder, attributes)),
        });
    }

    /// `internal_date` as in IMAP: `09-Jan-2026 23:30:00 -0800`. `flags` with spaces between.
    pub fn append(&self, user: &str, folder: &str, flags: &str, internal_date: &str, mime: &[u8]) {
        let date = internal_date.replacen(' ', "0", usize::from(internal_date.starts_with(' ')));
        let date = OffsetDateTime::parse(&date, DATE_TIME).ok();
        let day = sure(date, "internal_date is no IMAP date").date();
        self.folder(user, folder, |folder| {
            folder.mails.push(Mail {
                uid: folder.next_uid(),
                flags: flags.split_whitespace().map(str::to_owned).collect(),
                internal_date: internal_date.to_owned(),
                day,
                mime: mime.to_vec(),
            });
        });
    }

    pub fn set_uidvalidity(&self, user: &str, folder: &str, value: u32) {
        self.folder(user, folder, |folder| folder.uidvalidity = value);
    }

    fn user<T>(&self, user: &str, act: impl FnOnce(&mut User) -> T) -> T {
        let mut state = self.shared.lock();
        act(sure(state.users.get_mut(user), "no such user"))
    }

    fn folder<T>(&self, user: &str, folder: &str, act: impl FnOnce(&mut Folder) -> T) -> T {
        self.user(user, |user| {
            act(sure(user.folder(folder), "no such folder"))
        })
    }

    /// The next `times` commands of this name get this line in place of the real answer, for
    /// example `NO [UNAVAILABLE]`. After `BYE` the server closes the connection.
    ///
    /// The name is the first words of the command, for example `UID FETCH`; `*` is every command.
    /// Of several answers and faults that fit, the one added first is used, one per command.
    pub fn answer(&self, command: &str, times: usize, line: &str) {
        let word = line.split(' ').next().unwrap_or_default();
        let known = ["OK", "NO", "BAD", "BYE"].contains(&word);
        sure(
            known.then_some(()),
            "an answer begins with OK, NO, BAD or BYE",
        );
        self.plan(command, times, Act::Answer(line.to_owned()));
    }

    /// Like [`Self::answer`]. `Delay` waits, then does the command.
    pub fn fault(&self, command: &str, times: usize, fault: Fault) {
        let status = matches!(
            fault,
            Fault::Status(_) | Fault::StatusWithRetryAfter(..) | Fault::ApplyThenStatus(..)
        );
        sure((!status).then_some(()), "IMAP has no status, use `answer`");
        self.plan(command, times, Act::Fault(fault));
    }

    fn plan(&self, command: &str, times: usize, act: Act) {
        let mut state = self.shared.lock();
        state.planned.push((command.to_owned(), times, act));
    }

    /// Each command without its tag, in order. A sign-in is only its name.
    pub fn commands(&self) -> Vec<String> {
        self.shared.lock().log.clone()
    }
}

impl Drop for FakeImap {
    fn drop(&mut self) {
        std::fs::remove_file(&self.ca_file).ok();
    }
}

async fn serve(
    shared: &Shared,
    tls: &TlsAcceptor,
    tcp: TcpStream,
    starttls: bool,
) -> io::Result<()> {
    tcp.set_nodelay(true)?;
    if !starttls {
        let mut session = Session::new(shared, tls.accept(tcp).await?, true);
        session.greet().await?;
        return session.run().await.map(drop);
    }
    let mut plain = Session::new(shared, tcp, false);
    plain.greet().await?;
    if plain.run().await? == Next::StartTls {
        let tcp = plain.io.into_inner();
        // No second greeting.
        Session::new(shared, tls.accept(tcp).await?, true)
            .run()
            .await?;
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Next {
    Go,
    Close,
    StartTls,
}

struct Session<'a, S> {
    shared: &'a Shared,
    io: BufReader<S>,
    secure: bool,
    user: Option<String>,
    folder: Option<String>,
}

/// The untagged lines, and the tagged one without its tag.
type Reply = (Vec<u8>, String);

fn say(line: &str) -> Reply {
    (Vec::new(), line.to_owned())
}

fn bad() -> Reply {
    say("BAD this server does not know that")
}

impl<'a, S: AsyncRead + AsyncWrite + Unpin> Session<'a, S> {
    fn new(shared: &'a Shared, io: S, secure: bool) -> Self {
        Self {
            shared,
            io: BufReader::new(io),
            secure,
            user: None,
            folder: None,
        }
    }

    fn capability(&self) -> &'static str {
        if self.secure {
            "CAPABILITY IMAP4rev1 SASL-IR AUTH=PLAIN SPECIAL-USE"
        } else {
            "CAPABILITY IMAP4rev1 STARTTLS LOGINDISABLED"
        }
    }

    async fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.io.write_all(bytes).await?;
        self.io.flush().await
    }

    async fn greet(&mut self) -> io::Result<()> {
        let line = format!("* OK [{}] ready\r\n", self.capability());
        self.send(line.as_bytes()).await
    }

    /// One command. A literal in it becomes a quoted string.
    async fn command(&mut self) -> io::Result<Option<String>> {
        let mut command = String::new();
        loop {
            let mut line = Vec::new();
            if self.io.read_until(b'\n', &mut line).await? == 0 {
                return Ok(None);
            }
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            let literal = line.strip_suffix('}').and_then(|line| {
                let (before, length) = line.rsplit_once('{')?;
                Some((before, length.parse::<usize>().ok()?))
            });
            let Some((before, length)) = literal else {
                command.push_str(line);
                return Ok(Some(command));
            };
            command.push_str(before);
            self.send(b"+ go on\r\n").await?;
            let mut bytes = vec![0; length];
            self.io.read_exact(&mut bytes).await?;
            command.push_str(&quoted(&String::from_utf8_lossy(&bytes)));
        }
    }

    async fn run(&mut self) -> io::Result<Next> {
        while let Some(line) = self.command().await? {
            let (tag, line) = line.split_once(' ').unwrap_or((&line, ""));
            let next = self.one(tag, line).await?;
            if next != Next::Go {
                return Ok(next);
            }
        }
        Ok(Next::Close)
    }

    async fn one(&mut self, tag: &str, line: &str) -> io::Result<Next> {
        let words = words(line);
        let name = words.first().map_or_default(|word| word.to_uppercase());
        let shown = match name.as_str() {
            "LOGIN" => "LOGIN".to_owned(),
            "AUTHENTICATE" => words.iter().take(2).cloned().collect::<Vec<_>>().join(" "),
            _ => line.to_owned(),
        };
        let act = self.shared.note(&shown);
        let mut apply_then_drop = false;
        match act {
            Some(Act::Answer(line)) if line.starts_with("BYE") => {
                self.send(format!("* {line}\r\n").as_bytes()).await?;
                return Ok(Next::Close);
            }
            Some(Act::Answer(line)) => {
                self.send(format!("{tag} {line}\r\n").as_bytes()).await?;
                return Ok(Next::Go);
            }
            Some(Act::Fault(Fault::Delay(wait))) => tokio::time::sleep(wait).await,
            Some(Act::Fault(Fault::ApplyThenDrop)) => apply_then_drop = true,
            Some(Act::Fault(_)) => return Ok(Next::Close),
            None => {}
        }
        let (mut out, last) = if name == "AUTHENTICATE" {
            self.authenticate(&words).await?
        } else {
            self.reply(&name, &words)
        };
        if apply_then_drop {
            return Ok(Next::Close);
        }
        out.extend_from_slice(format!("{tag} {last}\r\n").as_bytes());
        self.send(&out).await?;
        Ok(match name.as_str() {
            "LOGOUT" => Next::Close,
            "STARTTLS" if last.starts_with("OK") => Next::StartTls,
            _ => Next::Go,
        })
    }

    async fn authenticate(&mut self, words: &[String]) -> io::Result<Reply> {
        if !self.secure
            || self.user.is_some()
            || !words[1..]
                .first()
                .is_some_and(|w| w.eq_ignore_ascii_case("PLAIN"))
        {
            return Ok(bad());
        }
        let response = if let Some(first) = words.get(2) {
            first.clone()
        } else {
            self.send(b"+ \r\n").await?;
            self.command().await?.unwrap_or_default()
        };
        let bytes = STANDARD.decode(response).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let mut parts = text.split('\0').skip(1);
        let (user, password) = (parts.next(), parts.next());
        Ok(self.sign_in(user.unwrap_or_default(), password.unwrap_or_default()))
    }

    fn sign_in(&mut self, user: &str, password: &str) -> Reply {
        let state = self.shared.lock();
        // As real servers do, the text tells more than a log may hold.
        if state.users.get(user).is_none_or(|u| u.password != password) {
            return say("NO [AUTHENTICATIONFAILED] no such user or password (hunter2)");
        }
        self.user = Some(user.to_owned());
        say("OK signed in")
    }

    fn reply(&mut self, name: &str, words: &[String]) -> Reply {
        let argument = |at: usize| words.get(at).map_or_default(String::as_str);
        match (name, words.len()) {
            ("CAPABILITY", 1) => (
                format!("* {}\r\n", self.capability()).into_bytes(),
                "OK done".to_owned(),
            ),
            ("NOOP", 1) => say("OK done"),
            ("LOGOUT", 1) => (b"* BYE see you\r\n".to_vec(), "OK done".to_owned()),
            ("STARTTLS", 1) if !self.secure => say("OK begin"),
            ("LOGIN", 3) if self.secure && self.user.is_none() => {
                self.sign_in(argument(1), argument(2))
            }
            _ => {
                let shared = self.shared;
                let mut state = shared.lock();
                let user = self
                    .user
                    .as_ref()
                    .and_then(|user| state.users.get_mut(user));
                let Some(user) = user else { return bad() };
                match (name, words.len()) {
                    ("LIST", 3) => folders(user, shared.separator, argument(1), argument(2)),
                    ("STATUS", 3) => status(user, argument(1), argument(2)),
                    ("EXAMINE", 2) => {
                        let (reply, folder) = examine(user, argument(1));
                        self.folder = folder;
                        reply
                    }
                    ("UID", _) => {
                        let folder = self.folder.as_ref().and_then(|name| user.folder(name));
                        let Some(folder) = folder else { return bad() };
                        match argument(1).to_uppercase().as_str() {
                            "SEARCH" => search(folder, &words[2..]),
                            "FETCH" if words.len() == 4 => fetch(folder, argument(2), argument(3)),
                            _ => bad(),
                        }
                    }
                    _ => bad(),
                }
            }
        }
    }
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The words of a command. A quoted string loses its quotes, a list in `()` is one word.
fn words(line: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let (mut quote, mut escape, mut depth) = (false, false, 0_usize);
    for c in line.chars() {
        let last = words.len() - 1;
        match c {
            ' ' if !quote && depth == 0 => {
                words.push(String::new());
                continue;
            }
            '\\' if quote && !escape => {
                escape = true;
                continue;
            }
            '"' if !escape => {
                quote = !quote;
                continue;
            }
            '(' if !quote => depth += 1,
            ')' if !quote => depth = depth.saturating_sub(1),
            _ => {}
        }
        escape = false;
        words[last].push(c);
    }
    words
}

fn folders(user: &User, separator: char, reference: &str, pattern: &str) -> Reply {
    if !reference.is_empty() || pattern != "*" {
        return bad();
    }
    let mut out = Vec::new();
    for folder in &user.folders {
        let start = format!(
            "* LIST ({}) {} ",
            folder.attributes,
            quoted(&separator.to_string())
        );
        out.extend_from_slice(start.as_bytes());
        out.extend(wire::string(wire::utf7(&folder.name).as_bytes()));
        out.extend_from_slice(b"\r\n");
    }
    (out, "OK done".to_owned())
}

/// The folder that has this name on the wire.
fn named<'u>(user: &'u User, name: &str) -> Result<&'u Folder, Reply> {
    let folder = user.folders.iter().find(|folder| {
        wire::utf7(&folder.name) == name
            || (folder.is_inbox() && name.eq_ignore_ascii_case("INBOX"))
    });
    match folder {
        Some(folder) if folder.selectable() => Ok(folder),
        Some(_) => Err(say("NO this folder holds no mail (hunter2)")),
        None => Err(say("NO [NONEXISTENT] no such folder (hunter2)")),
    }
}

fn status(user: &User, name: &str, items: &str) -> Reply {
    let folder = match named(user, name) {
        Ok(folder) => folder,
        Err(reply) => return reply,
    };
    if !items.eq_ignore_ascii_case("(MESSAGES)") {
        return bad();
    }
    let line = format!(
        "* STATUS {} (MESSAGES {})\r\n",
        quoted(name),
        folder.mails.len()
    );
    (line.into_bytes(), "OK done".to_owned())
}

fn examine(user: &User, name: &str) -> (Reply, Option<String>) {
    let folder = match named(user, name) {
        Ok(folder) => folder,
        // The folder that was open is closed.
        Err(reply) => return (reply, None),
    };
    let lines = format!(
        "* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft)\r\n\
         * {} EXISTS\r\n* 0 RECENT\r\n\
         * OK [UIDVALIDITY {}] valid\r\n* OK [UIDNEXT {}] next\r\n",
        folder.mails.len(),
        folder.uidvalidity,
        folder.next_uid()
    );
    let reply = (lines.into_bytes(), "OK [READ-ONLY] open".to_owned());
    (reply, Some(folder.name.clone()))
}

fn search(folder: &Folder, keys: &[String]) -> Reply {
    let mut found: Vec<&Mail> = folder.mails.iter().collect();
    let mut keys = keys.iter();
    while let Some(key) = keys.next() {
        let key = key.to_uppercase();
        if key == "ALL" {
            continue;
        }
        if key == "UID" {
            let set = keys.next().map_or_default(String::as_str);
            if in_set(set, 0, folder.next_uid() - 1).is_none() {
                return bad();
            }
            found.retain(|mail| in_set(set, mail.uid, folder.next_uid() - 1) == Some(true));
            continue;
        }
        let day = keys.next().and_then(|day| Date::parse(day, DATE).ok());
        match (key.as_str(), day) {
            // The day where the message was received, as RFC 3501 says, and not the day in UTC.
            ("SINCE", Some(day)) => found.retain(|mail| mail.day >= day),
            ("BEFORE", Some(day)) => found.retain(|mail| mail.day < day),
            _ => return bad(),
        }
    }
    let uids: Vec<String> = found.iter().map(|mail| format!(" {}", mail.uid)).collect();
    (
        format!("* SEARCH{}\r\n", uids.concat()).into_bytes(),
        "OK done".to_owned(),
    )
}

fn in_set(set: &str, uid: u32, last: u32) -> Option<bool> {
    let number = |text: &str| {
        if text == "*" {
            Some(last)
        } else {
            text.parse().ok()
        }
    };
    let mut inside = false;
    for range in set.split(',') {
        let (from, to) = range.split_once(':').unwrap_or((range, range));
        let (from, to): (u32, u32) = (number(from)?, number(to)?);
        inside |= (from.min(to)..=from.max(to)).contains(&uid);
    }
    Some(inside)
}

fn fetch(folder: &mut Folder, set: &str, items: &str) -> Reply {
    let last = folder.mails.last().map_or(0, |mail| mail.uid);
    let items = items
        .strip_prefix('(')
        .and_then(|items| items.strip_suffix(')'))
        .unwrap_or(items);
    let mut out = Vec::new();
    for (at, mail) in folder.mails.iter_mut().enumerate() {
        match in_set(set, mail.uid, last) {
            None => return bad(),
            Some(false) => continue,
            Some(true) => {}
        }
        let mut line = format!("* {} FETCH (UID {}", at + 1, mail.uid).into_bytes();
        for item in items.split(' ') {
            let item = item.to_uppercase();
            let value = match item.as_str() {
                "UID" => continue,
                "FLAGS" => format!("({})", mail.flags.join(" ")).into_bytes(),
                "INTERNALDATE" => wire::string(mail.internal_date.as_bytes()),
                "RFC822.SIZE" => mail.mime.len().to_string().into_bytes(),
                "ENVELOPE" => wire::envelope(&mail.mime),
                "BODYSTRUCTURE" => wire::body_structure(&mail.mime),
                "BODY[]" | "BODY.PEEK[]" => wire::literal(&mail.mime),
                "BODY[HEADER]" | "BODY.PEEK[HEADER]" => {
                    wire::literal(wire::header_block(&mail.mime))
                }
                _ => return bad(),
            };
            // Also after EXAMINE, where a real server would not: a reader must never ask for it.
            if item.starts_with("BODY[") && !mail.flags.iter().any(|f| f == "\\Seen") {
                mail.flags.push("\\Seen".to_owned());
            }
            line.extend_from_slice(format!(" {} ", item.replace(".PEEK", "")).as_bytes());
            line.extend(value);
        }
        out.extend(line);
        out.extend_from_slice(b")\r\n");
    }
    (out, "OK done".to_owned())
}
