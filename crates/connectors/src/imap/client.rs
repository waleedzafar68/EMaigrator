//! One signed-in IMAP connection: the driver of io-imap, TLS, the sign-in, time limits and the
//! one table that turns an answer of the server into a code and a class.

use std::{
    fmt, io,
    net::SocketAddr,
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};

use emaigrator_core::{ErrorClass, ErrorCode, ImapSettings, MailError};
use io_imap::{
    client::{ImapClientAsync, ImapClientError},
    codec::{
        CommandCodec,
        encode::{Encoder as _, Fragment},
        fragmentizer::{FragmentInfo, Fragmentizer},
    },
    coroutine::{ImapCoroutine, ImapCoroutineState as St, ImapYield},
    has_imap_capability,
    rfc3501::{
        fetch::ImapMessageFetchError,
        greeting::ImapGreetingGetError,
        login::{ImapLoginError, ImapLoginOptions},
        starttls::ImapStartTlsError,
    },
    sasl::auth_plain::{ImapAuthPlainError, ImapAuthPlainOptions},
    send::{ImapSend, ImapSendBudget, ImapSendError, ImapSendOutput},
    types::{
        auth::AuthMechanism,
        command::{Command, CommandBody},
        core::{Tag, TagGenerator},
        response::{Capability, StatusKind},
    },
};
use rustls_platform_verifier::Verifier;
use secrecy::{ExposeSecret as _, SecretString};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf},
    net::TcpStream,
    time::{Sleep, timeout},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        self, ClientConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName, pem::PemObject as _},
    },
};

use super::{Dialed, Dialer, Limits, Stream};
use crate::{ImapTls, Pacer, Permit, hostguard};

const CONNECT: Duration = Duration::from_secs(30);
/// For a server that takes or sends one byte a minute. The hour is enough for the largest body on a
/// slow line.
const LONGEST_FETCH: Duration = Duration::from_hours(1);
const LONGEST_CALL: Duration = Duration::from_mins(5);
/// What an answer may hold besides one body.
const LINES: ImapSendBudget = ImapSendBudget {
    responses: 100_000,
    octets: 16 * 1024 * 1024,
};
/// What a folder list may hold in all. Every scan and every test begins with one, so a hostile
/// server must not cost much memory there.
const FOLDER_LIST: u32 = 4 * 1024 * 1024;
/// And the count of one folder, which is one short line.
const COUNT: u32 = 64 * 1024;
/// What the sign-in, or the answer with a body, may hold in lines. Small, because a line that is
/// all short words takes about 40 times its size in memory. A literal takes only its size.
const WORDS: u32 = 1024 * 1024;

pub fn error(class: ErrorClass, code: &str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

pub const TRANSIENT: ErrorClass = ErrorClass::Transient { retry_after: None };

fn untrusted() -> MailError {
    error(ErrorClass::Fatal, "imap:tls-handshake-failed")
}

/// What was asked. The same answer means different things.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    SignIn,
    Examine,
    /// The folder list.
    List,
    /// The count of one folder.
    Count,
    Other,
    /// Many messages, without their bodies.
    Fetch,
    /// One message with its body.
    Body,
    /// A new folder.
    Create,
    /// One message goes to the server.
    Append,
}

/// The error, and whether the session can go on.
fn explain(stage: Stage, failed: &ImapClientError) -> (MailError, bool) {
    use ErrorClass::{Fatal, Gone, Rejected, Unavailable};

    let signing_in = stage == Stage::SignIn;
    if let Some(status) = failed.status() {
        if status.kind == StatusKind::Bad {
            return (error(Rejected, "imap:command-bad"), true);
        }
        let code = status.code_bytes().unwrap_or_default().to_ascii_uppercase();
        let word = code.split(|&b| b == b' ').next().unwrap_or_default();
        return match word {
            b"THROTTLED" | b"INUSE" => {
                let class = ErrorClass::Throttled { retry_after: None };
                (error(class, "imap:throttled"), false)
            }
            b"UNAVAILABLE" => (error(Unavailable, "imap:unavailable"), true),
            b"LIMIT" if signing_in => (error(Unavailable, "imap:limit"), true),
            b"LIMIT" => (error(Rejected, "imap:limit"), true),
            b"NONEXISTENT" | b"TRYCREATE" if [Stage::Examine, Stage::Append].contains(&stage) => {
                (error(Gone, "imap:folder-not-found"), true)
            }
            // The rest of the mail would not fit either.
            b"OVERQUOTA" if [Stage::Create, Stage::Append].contains(&stage) => {
                (error(Fatal, "imap:over-quota"), true)
            }
            b"TOOBIG" if stage == Stage::Append => (error(Rejected, "imap:too-big"), true),
            _ if signing_in => (error(Fatal, "imap:auth-failed"), true),
            _ => (error(Rejected, "imap:command-no"), true),
        };
    }
    // While nobody is signed in, no message is at fault: the whole mailbox waits.
    let passing = if signing_in { Unavailable } else { TRANSIENT };
    let code = match failed {
        // A password that no command can carry.
        ImapClientError::InvalidLoginCredentials(_) => {
            return (error(Fatal, "imap:auth-failed"), false);
        }
        ImapClientError::Io(io) if io.kind() == io::ErrorKind::TimedOut => "imap:timeout",
        ImapClientError::Io(io) if io.kind() == io::ErrorKind::InvalidData => "imap:protocol-error",
        ImapClientError::Greeting(ImapGreetingGetError::Bye(_))
        | ImapClientError::Login(ImapLoginError::Bye(_))
        | ImapClientError::AuthPlain(ImapAuthPlainError::Bye(_))
        | ImapClientError::StartTls(ImapStartTlsError::Bye(_)) => "imap:unavailable",
        _ if failed.is_connection_lost() => "imap:connection-lost",
        _ if stage == Stage::List && is_too_long(failed) => {
            return (error(Fatal, "imap:folder-list-too-big"), true);
        }
        // After an `APPEND` it says nothing about the message, which can be there.
        _ if !signing_in && stage != Stage::Append && is_too_long(failed) => {
            return (error(Rejected, "imap:too-big"), true);
        }
        _ => "imap:protocol-error",
    };
    (error(passing, code), false)
}

/// One line, or the whole answer, is over the limit. [`Exchange`] has read the answer to its end.
fn is_too_long(failed: &ImapClientError) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(failed);
    while let Some(cause) = source {
        if let Some(ImapSendError::MessageTooLong(_) | ImapSendError::ResponseTooLong(_)) =
            cause.downcast_ref()
        {
            return true;
        }
        source = cause.source();
    }
    false
}

/// Ends a read or a write that makes no progress for the idle limit. A slow answer may take long
/// as a whole.
pub struct Idle<S> {
    io: S,
    limit: Duration,
    alarm: Option<Pin<Box<Sleep>>>,
    /// Bytes may still wait in the TLS layer. They go out before the next read waits.
    unflushed: bool,
}

impl<S: Unpin> Idle<S> {
    fn new(io: S, limit: Duration) -> Self {
        Self {
            io,
            limit,
            alarm: None,
            unflushed: false,
        }
    }

    fn watch<T>(
        &mut self,
        context: &mut Context<'_>,
        poll: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if let Poll::Ready(result) = poll(Pin::new(&mut self.io), context) {
            self.alarm = None;
            return Poll::Ready(result);
        }
        let limit = self.limit;
        let alarm = self
            .alarm
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        ready!(alarm.as_mut().poll(context));
        self.alarm = None;
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for Idle<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.unflushed {
            ready!(this.watch(context, AsyncWrite::poll_flush))?;
            this.unflushed = false;
        }
        this.watch(context, |io, context| io.poll_read(context, buffer))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for Idle<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.unflushed = true;
        this.watch(context, |io, context| io.poll_write(context, bytes))
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().watch(context, AsyncWrite::poll_flush)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().watch(context, AsyncWrite::poll_shutdown)
    }
}

/// Where the connection goes.
pub struct Server {
    pub host: String,
    pub port: u16,
    pub tls: ImapTls,
}

impl fmt::Display for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{} ({:?})", self.host, self.port, self.tls)
    }
}

pub fn trust(extra_ca_file: Option<&Path>) -> Result<ClientConfig, MailError> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = match extra_ca_file {
        None => Verifier::new(provider.clone()),
        Some(file) => {
            let config = |_| error(ErrorClass::Fatal, "imap:config");
            let roots: Vec<_> = CertificateDer::pem_file_iter(file)
                .and_then(Iterator::collect)
                .map_err(config)?;
            if roots.is_empty() {
                return Err(error(ErrorClass::Fatal, "imap:config"));
            }
            Verifier::new_with_extra_roots(roots, provider.clone())
        }
    };
    let config = |verifier| -> Result<_, rustls::Error> {
        Ok(ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth())
    };
    verifier.and_then(config).map_err(|_| untrusted())
}

/// Connects to the checked addresses only, and hands out a stream with TLS.
pub fn dialer(
    server: Server,
    settings: &ImapSettings,
    idle: Duration,
) -> Result<Dialer, MailError> {
    let tls = TlsConnector::from(Arc::new(trust(settings.extra_ca_file.as_deref())?));
    let bare = server.host.trim_end_matches('.');
    let bare = bare.trim_start_matches('[').trim_end_matches(']');
    let name = ServerName::try_from(bare.to_owned())
        .map_err(|_| error(ErrorClass::Fatal, "imap:config"))?;
    let shared = Arc::new((server, settings.clone(), tls, name));
    Ok(Box::new(move || {
        let shared = shared.clone();
        Box::pin(async move {
            let (server, settings, tls, name) = &*shared;
            let addresses = hostguard::resolve(&server.host, server.port, settings).await?;
            let mut tcp = connect(&addresses).await?;
            let implicit = server.tls == ImapTls::Implicit;
            if !implicit {
                tcp = start_tls(tcp, idle).await?;
            }
            let unavailable = |code| error(ErrorClass::Unavailable, code);
            let io = match timeout(idle, tls.connect(name.clone(), tcp)).await {
                Ok(Ok(io)) => io,
                // The TLS layer itself says no. Anything else is the network.
                Ok(Err(e))
                    if e.get_ref().is_some_and(
                        <dyn std::error::Error + Send + Sync>::is::<rustls::Error>,
                    ) =>
                {
                    return Err(untrusted());
                }
                Ok(Err(_)) => return Err(unavailable("imap:connection-lost")),
                Err(_) => return Err(unavailable("imap:timeout")),
            };
            Ok(Dialed {
                io: Box::new(io),
                greets: implicit,
            })
        })
    }))
}

async fn connect(addresses: &[SocketAddr]) -> Result<TcpStream, MailError> {
    let tcp = timeout(CONNECT, TcpStream::connect(addresses)).await;
    let tcp = tcp.ok().and_then(Result::ok);
    let tcp = tcp.ok_or_else(|| error(ErrorClass::Unavailable, "imap:connect-failed"))?;
    // Only slower without it.
    tcp.set_nodelay(true).ok();
    Ok(tcp)
}

/// Never goes on without TLS. Bytes that came before the handshake could be anybody's.
async fn start_tls(tcp: TcpStream, idle: Duration) -> Result<TcpStream, MailError> {
    let mut imap = Imap::new(Idle::new(tcp, idle), WORDS);
    match timeout(LONGEST_CALL, imap.starttls()).await {
        Ok(Ok(early)) if early.is_empty() => Ok(imap.io.io),
        Ok(
            Ok(_)
            | Err(ImapClientError::StartTls(ImapStartTlsError::No(_) | ImapStartTlsError::Bad(_))),
        ) => Err(untrusted()),
        Ok(Err(failed)) => Err(explain(Stage::SignIn, &failed).0),
        Err(_) => Err(error(ErrorClass::Unavailable, "imap:timeout")),
    }
}

/// One command with all lines of its answer. The commands of the library would keep only the last
/// `SEARCH` line, decode folder names for good, and hold up to 1 GiB of lines.
struct Exchange {
    send: ImapSend<CommandCodec>,
    too_long: Option<ImapSendError>,
    /// The server must ask for the bytes that come next, and has not answered the command yet.
    waits_for_go: bool,
}

impl ImapCoroutine for Exchange {
    type Yield = ImapYield;
    type Return = Result<ImapSendOutput, ImapMessageFetchError>;

    fn resume(
        &mut self,
        fragmentizer: &mut Fragmentizer,
        mut arg: Option<&[u8]>,
    ) -> St<Self::Yield, Self::Return> {
        let mut out = loop {
            match ImapCoroutine::resume(&mut self.send, fragmentizer, arg.take()) {
                St::Yielded(wish) => return St::Yielded(wish),
                // The rest of the answer still comes. The next command must not take it for its own.
                St::Complete(Err(
                    e @ (ImapSendError::MessageTooLong(_) | ImapSendError::ResponseTooLong(_)),
                )) => self.too_long = Some(e),
                St::Complete(Err(e)) => return St::Complete(Err(e.into())),
                St::Complete(Ok(out)) => break out,
            }
        };
        St::Complete(match (out.bye.take(), out.tagged.take()) {
            (Some(bye), _) => Err(ImapMessageFetchError::Bye(bye.text.to_string())),
            (None, None) if self.waits_for_go => Ok(out),
            (None, None) => Err(ImapMessageFetchError::MissingTagged),
            // An OK before the bytes makes no sense.
            (None, Some(tagged)) => match tagged.body.kind {
                StatusKind::Ok if self.waits_for_go => Err(ImapMessageFetchError::MissingTagged),
                StatusKind::Ok => {
                    out.tagged = Some(tagged);
                    self.too_long.take().map_or(Ok(out), |e| Err(e.into()))
                }
                StatusKind::No => Err(ImapMessageFetchError::No(tagged.body.into())),
                StatusKind::Bad => Err(ImapMessageFetchError::Bad(tagged.body.into())),
            },
        })
    }
}

/// The folder that is open for reading.
#[derive(Clone, PartialEq, Eq)]
pub struct Selected {
    pub native: String,
    pub uidvalidity: u32,
    pub exists: u32,
}

/// Holds one permit of the pacer for as long as it lives.
pub struct Session {
    imap: Imap<Idle<Box<dyn Stream>>>,
    limits: Limits,
    pacer: Arc<Pacer>,
    /// A call began and did not end well. The socket may hold the rest of an old answer, so the
    /// session must not be used again.
    pub broken: bool,
    pub selected: Option<Selected>,
    /// What the server said with the sign-in that it can do. Often nothing.
    pub capabilities: Vec<Capability<'static>>,
    _permit: Permit,
}

impl Session {
    /// Waits for a permit, connects and signs in, once.
    pub async fn open(
        dial: &Dialer,
        account: &str,
        password: &SecretString,
        pacer: &Arc<Pacer>,
        limits: Limits,
    ) -> Result<Self, MailError> {
        let permit = pacer.acquire(1, 0).await;
        let sign_in = Self::sign_in(dial, account, password, pacer, limits, permit);
        let late = |_| Err(error(ErrorClass::Unavailable, "imap:timeout"));
        timeout(LONGEST_CALL, sign_in).await.unwrap_or_else(late)
    }

    async fn sign_in(
        dial: &Dialer,
        account: &str,
        password: &SecretString,
        pacer: &Arc<Pacer>,
        limits: Limits,
        permit: Permit,
    ) -> Result<Self, MailError> {
        let Dialed { io, greets } = dial().await?;
        let mut session = Self {
            imap: Imap::new(Idle::new(io, limits.idle), WORDS),
            limits,
            pacer: pacer.clone(),
            broken: false,
            selected: None,
            capabilities: Vec::new(),
            _permit: permit,
        };
        let Self { imap, broken, .. } = &mut session;
        let capabilities = if greets {
            let greeting = call(broken, pacer, Stage::SignIn, imap.greeting()).await?;
            greeting.capability
        } else {
            call(broken, pacer, Stage::SignIn, imap.capability()).await?
        };
        let password = password.expose_secret();
        // The list from before the sign-in is often a shorter one.
        let told = if has_imap_capability!(capabilities, Auth(AuthMechanism::Plain)) {
            let options = ImapAuthPlainOptions {
                initial_request: has_imap_capability!(capabilities, SaslIr),
                ..ImapAuthPlainOptions::default()
            };
            let sign_in = imap.auth_plain(None, account, password, options);
            call(broken, pacer, Stage::SignIn, sign_in).await?
        } else {
            let sign_in = imap.login(account, password, ImapLoginOptions::default());
            call(broken, pacer, Stage::SignIn, sign_in).await?
        };
        session.capabilities = told;
        Ok(session)
    }

    pub async fn exchange(
        &mut self,
        stage: Stage,
        command: CommandBody<'static>,
    ) -> Result<ImapSendOutput, MailError> {
        let mut send = ImapSend::command(command);
        send.budget = LINES;
        let Limits { line, response, .. } = self.limits;
        // These answers need less in all. No line of them may be longer than that, so that a
        // longer one is refused before it is parsed.
        let most = match stage {
            Stage::List => Some(FOLDER_LIST),
            Stage::Count => Some(COUNT),
            _ => None,
        };
        if let Some(most) = most {
            send.budget.octets = most as usize;
        }
        if stage == Stage::Body {
            send.budget.octets += response as usize;
            self.imap.begin(response, WORDS);
        } else {
            self.imap
                .begin(most.map_or(line, |most| most.min(line)), u32::MAX);
        }
        let run = self.imap.run(Exchange {
            send,
            too_long: None,
            waits_for_go: false,
        });
        let result = call(&mut self.broken, &self.pacer, stage, run).await;
        // Gives the memory of the largest body back.
        self.imap.begin(line, u32::MAX);
        result
    }

    /// `command` is an `APPEND` with an empty message. `message` goes in its place, byte for byte.
    pub async fn append(
        &mut self,
        command: CommandBody<'static>,
        message: &[u8],
    ) -> Result<ImapSendOutput, MailError> {
        self.imap.begin(self.limits.line, WORDS);
        let run = self.imap.append(command, message);
        call(&mut self.broken, &self.pacer, Stage::Append, run).await
    }

    /// For an answer that makes no sense. The next command gets a new session.
    pub fn nonsense(&mut self) -> MailError {
        self.broken = true;
        error(TRANSIENT, "imap:protocol-error")
    }
}

async fn call<T>(
    broken: &mut bool,
    pacer: &Pacer,
    stage: Stage,
    run: impl Future<Output = Result<T, ImapClientError>>,
) -> Result<T, MailError> {
    // Stays so when this future is dropped.
    *broken = true;
    let longest = match stage {
        Stage::Fetch | Stage::Body | Stage::Append => LONGEST_FETCH,
        Stage::SignIn
        | Stage::Examine
        | Stage::List
        | Stage::Count
        | Stage::Create
        | Stage::Other => LONGEST_CALL,
    };
    let result = timeout(longest, run).await;
    let failed = match result {
        Ok(Ok(value)) => {
            *broken = false;
            return Ok(value);
        }
        Ok(Err(failed)) => failed,
        Err(_) => io::Error::from(io::ErrorKind::TimedOut).into(),
    };
    let (error, usable) = explain(stage, &failed);
    *broken = !usable;
    if matches!(error.class, ErrorClass::Throttled { .. }) {
        pacer.throttled(None);
    }
    Err(error)
}

// The driver of the trial, as it was tested there: one struct and one pump. New are the limits for
// each command, and an APPEND of our own: the one of the library encodes the name of a folder that
// has its code already, and refuses a NUL byte.

pub struct Imap<S> {
    io: S,
    frag: Fragmentizer,
    tags: TagGenerator,
    buf: Vec<u8>,
    /// Follows the stream without keeping it, to tell lines from literals.
    shape: Fragmentizer,
    /// How many bytes may still come outside of literals.
    words: i64,
}

fn eof() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "IMAP server closed the connection",
    )
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Imap<S> {
    /// `io` is an open socket (TLS already done). Call `greeting()` next.
    pub fn new(io: S, max_response: u32) -> Self {
        Self {
            io,
            frag: Fragmentizer::new(max_response),
            tags: TagGenerator::new(),
            buf: vec![0; 64 * 1024],
            shape: Fragmentizer::new(0),
            words: WORDS.into(),
        }
    }

    /// Sets the longest message, and the most bytes outside of literals, for the next command.
    fn begin(&mut self, max_response: u32, words: u32) {
        let mut next = Fragmentizer::new(max_response);
        // What came after the end of the last answer. It is less than one read.
        while self.frag.progress().is_some() {
            if self.frag.is_message_complete() {
                next.enqueue_bytes(self.frag.message_bytes());
            }
        }
        if !self.frag.is_message_complete() {
            next.enqueue_bytes(self.frag.message_bytes());
        }
        self.frag = next;
        self.words = words.into();
    }

    async fn fill(&mut self) -> io::Result<usize> {
        match self.io.read(&mut self.buf).await? {
            0 => Err(eof()),
            n => {
                self.count(n);
                if self.words < 0 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Ok(n)
            }
        }
    }

    fn count(&mut self, n: usize) {
        self.words -= i64::try_from(n).unwrap_or(i64::MAX);
        self.shape.enqueue_bytes(&self.buf[..n]);
        while let Some(fragment) = self.shape.progress() {
            if let FragmentInfo::Line {
                announcement: Some(literal),
                ..
            } = fragment
            {
                self.words += i64::from(literal.length);
            }
        }
    }

    /// Waits for the server before each literal, so that a refusal costs no message.
    async fn append(
        &mut self,
        body: CommandBody<'static>,
        message: &[u8],
    ) -> Result<ImapSendOutput, ImapClientError> {
        const NO_BYTES: &[u8] = b"{0}\r\n";
        let tag = self.tags.generate();
        let command = Command {
            tag: tag.clone(),
            body,
        };
        let parts: Vec<Fragment> = CommandCodec::new().encode(&command).collect();
        for part in parts {
            match part {
                Fragment::Line { mut data } => {
                    if data.ends_with(NO_BYTES) {
                        data.truncate(data.len() - NO_BYTES.len());
                        data.extend(format!("{{{}}}\r\n", message.len()).into_bytes());
                    }
                    self.io.write_all(&data).await?;
                    if data.ends_with(b"}\r\n") {
                        self.answer(&tag, true).await?;
                    }
                }
                // The name of a folder, for one that no quotes can hold.
                Fragment::Literal { data, .. } if !data.is_empty() => {
                    self.io.write_all(&data).await?;
                }
                Fragment::Literal { .. } => self.io.write_all(message).await?,
            }
        }
        self.answer(&tag, false).await
    }

    async fn answer(
        &mut self,
        tag: &Tag<'static>,
        waits_for_go: bool,
    ) -> Result<ImapSendOutput, ImapClientError> {
        let mut send = ImapSend::receive(tag.clone());
        send.budget = LINES;
        self.run(Exchange {
            send,
            too_long: None,
            waits_for_go,
        })
        .await
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> ImapClientAsync for Imap<S> {
    #[allow(clippy::manual_async_fn)]
    fn run<C, T, E>(&mut self, mut co: C) -> impl Future<Output = Result<T, ImapClientError>> + Send
    where
        C: ImapCoroutine<Yield = ImapYield, Return = Result<T, E>> + Send,
        T: Send,
        E: Send,
        ImapClientError: From<E>,
    {
        async move {
            let (mut got, mut tag) = (None::<usize>, None);
            loop {
                let arg: Option<&[u8]> = match (tag.as_ref(), got.take()) {
                    (_, Some(n)) => Some(&self.buf[..n]),
                    (Some(t), None) => Some(AsRef::<str>::as_ref(t).as_bytes()),
                    _ => None,
                };
                let step = co.resume(&mut self.frag, arg);
                tag = None;
                match step {
                    St::Complete(r) => return Ok(r?),
                    St::Yielded(ImapYield::WantsTag) => tag = Some(self.tags.generate()),
                    St::Yielded(ImapYield::WantsRead) => got = Some(self.fill().await?),
                    St::Yielded(ImapYield::WantsWrite(b)) => self.io.write_all(&b).await?,
                }
            }
        }
    }
}
