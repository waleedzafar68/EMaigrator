//! A mail server that takes mail in plain text, or with TLS from an authority of its own.

use std::{
    collections::VecDeque,
    io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
};
use tokio_rustls::TlsAcceptor;

use crate::imap::{certificate, listen};

/// Stops with the runtime of the test.
pub struct FakeSmtp {
    port: u16,
    shared: Arc<Mutex<Inner>>,
    ca_file: PathBuf,
}

#[derive(Default)]
struct Inner {
    replies: VecDeque<u16>,
    mails: Vec<String>,
    commands: Vec<String>,
    attempts: usize,
}

/// When the server speaks TLS, with a certificate of its own authority.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FakeTls {
    Never,
    AfterStartTls,
    AtOnce,
}

fn lock(shared: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FakeSmtp {
    /// In every refusal. Must not be found anywhere else.
    pub const REFUSAL: &str = "refusal-canary-5507";

    /// Plain text. One reply for each mail that arrives, then 250 for ever. 0: it takes the
    /// mail and leaves without an answer.
    pub async fn start(replies: &[u16]) -> Self {
        Self::start_with(replies, FakeTls::Never).await
    }

    /// # Panics
    /// When this computer has no free port.
    #[expect(clippy::expect_used, reason = "a test helper")]
    pub async fn start_with(replies: &[u16], tls: FakeTls) -> Self {
        let (ca_file, config) = certificate("localhost").expect("a certificate");
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let (listener, port) = listen().await;
        let shared = Arc::new(Mutex::new(Inner {
            replies: replies.iter().copied().collect(),
            ..Inner::default()
        }));
        let kept = shared.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                lock(&kept).attempts += 1;
                let (shared, acceptor) = (kept.clone(), acceptor.clone());
                // An error is a client that left.
                tokio::spawn(async move { serve(&shared, &acceptor, tcp, tls).await.ok() });
            }
        });
        Self {
            port,
            shared,
            ca_file,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The certificate of the test authority, for `smtp.extra_ca_file`. Gone with the server.
    pub fn ca_file(&self) -> PathBuf {
        self.ca_file.clone()
    }

    /// Those that it took, as they arrived.
    pub fn mails(&self) -> Vec<String> {
        lock(&self.shared).mails.clone()
    }

    /// What clients said besides the mails.
    pub fn commands(&self) -> Vec<String> {
        lock(&self.shared).commands.clone()
    }

    /// Connections.
    pub fn attempts(&self) -> usize {
        lock(&self.shared).attempts
    }
}

impl Drop for FakeSmtp {
    fn drop(&mut self) {
        std::fs::remove_file(&self.ca_file).ok();
    }
}

async fn serve(
    shared: &Mutex<Inner>,
    acceptor: &TlsAcceptor,
    tcp: TcpStream,
    tls: FakeTls,
) -> io::Result<()> {
    if tls == FakeTls::AtOnce {
        let stream = acceptor.accept(tcp).await?;
        return talk(shared, stream, true, false).await.map(drop);
    }
    let offered = tls == FakeTls::AfterStartTls;
    if let Some(tcp) = talk(shared, tcp, true, offered).await? {
        talk(shared, acceptor.accept(tcp).await?, false, false).await?;
    }
    Ok(())
}

/// Until the client leaves. `Some`: the stream, to go on with TLS.
async fn talk<S>(
    shared: &Mutex<Inner>,
    stream: S,
    greet: bool,
    starttls: bool,
) -> io::Result<Option<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut stream = BufReader::new(stream);
    if greet {
        stream.write_all(b"220 fake\r\n").await?;
    }
    loop {
        stream.flush().await?;
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        lock(shared).commands.push(line.trim_end().to_owned());
        let answer = match line.split_whitespace().next().unwrap_or_default() {
            "EHLO" => {
                let offer = if starttls { "250-STARTTLS\r\n" } else { "" };
                format!("250-fake\r\n{offer}250-8BITMIME\r\n250-SMTPUTF8\r\n250 AUTH PLAIN\r\n")
            }
            "STARTTLS" if starttls => {
                stream.write_all(b"220 go on\r\n").await?;
                return Ok(Some(stream.into_inner()));
            }
            "AUTH" => "235 welcome\r\n".to_owned(),
            "MAIL" | "RCPT" => "250 ok\r\n".to_owned(),
            "DATA" => {
                stream.write_all(b"354 go on\r\n").await?;
                stream.flush().await?;
                let mut mail = String::new();
                while !mail.ends_with("\r\n.\r\n") {
                    if stream.read_line(&mut mail).await? == 0 {
                        return Ok(None);
                    }
                }
                let mut inner = lock(shared);
                let code = inner.replies.pop_front().unwrap_or(250);
                if code == 0 {
                    inner.mails.push(mail);
                    return Ok(None);
                }
                if code == 250 {
                    inner.mails.push(mail);
                    "250 taken\r\n".to_owned()
                } else {
                    format!("{code} {}\r\n", FakeSmtp::REFUSAL)
                }
            }
            "QUIT" => {
                stream.write_all(b"221 bye\r\n").await?;
                stream.flush().await?;
                return Ok(None);
            }
            _ => "502 what\r\n".to_owned(),
        };
        stream.write_all(answer.as_bytes()).await?;
    }
}
