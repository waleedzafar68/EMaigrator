//! Tokio driver for io-imap: one struct, three pumps (command, streamed FETCH, streamed APPEND).
use io_imap::{
    client::{ImapClientAsync, ImapClientError},
    codec::{fragmentizer::Fragmentizer, imap_types::core::TagGenerator},
    coroutine::{ImapCoroutine, ImapCoroutineState as St, ImapYield},
    rfc3501::{
        append::{ImapMessageAppendOptions, ImapMessageAppendOutput},
        append_stream::{ImapMessageAppendStream, ImapMessageAppendStreamYield as Ay},
        fetch_stream::{ImapMessageFetchStream, ImapMessageFetchStreamOptions, ImapMessageFetchStreamYield as Fy},
    },
    types::mailbox::Mailbox,
};
use std::{io, num::NonZeroU32, sync::Arc};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::client::TlsStream;

pub struct Imap<S> {
    io: S,
    frag: Fragmentizer,
    tags: TagGenerator,
    buf: Vec<u8>,
}

fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "IMAP server closed the connection")
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Imap<S> {
    /// `io` is an open socket (TLS already done). Call `greeting()` next.
    pub fn new(io: S, max_response: u32) -> Self {
        Self { io, frag: Fragmentizer::new(max_response), tags: TagGenerator::new(), buf: vec![0; 64 * 1024] }
    }

    async fn fill(&mut self) -> io::Result<usize> {
        match self.io.read(&mut self.buf).await? {
            0 => Err(eof()),
            n => Ok(n),
        }
    }

    /// UID FETCH BODY.PEEK[] straight into `sink`. Returns the octets written.
    /// 0 means the server has no such UID: treat as "message gone", never as "copied".
    pub async fn fetch_body(
        &mut self,
        uid: NonZeroU32,
        max: u32,
        sink: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<u64, ImapClientError> {
        let opts = ImapMessageFetchStreamOptions { uid: true, max_literal_len: max, size: None };
        let mut co = ImapMessageFetchStream::new(uid, opts);
        let (mut written, mut got, mut tag) = (0u64, None::<usize>, None);
        let mut short = false;
        loop {
            let arg: Option<&[u8]> = match (tag.as_ref(), got.take()) {
                (_, Some(n)) => Some(&self.buf[..n]),
                (Some(t), None) => Some(AsRef::<str>::as_ref(t).as_bytes()),
                _ if short => Some(&[]),
                _ => None,
            };
            let step = co.resume(&mut self.frag, arg);
            tag = None;
            match step {
                St::Complete(r) => return Ok(r.map(|()| written)?),
                St::Yielded(Fy::WantsTag) => tag = Some(self.tags.generate()),
                St::Yielded(Fy::WantsRead) => got = Some(self.fill().await?),
                St::Yielded(Fy::WantsWrite(b)) => self.io.write_all(&b).await?,
                St::Yielded(Fy::BodyChunk(b)) => {
                    written += b.len() as u64;
                    sink.write_all(&b).await?;
                }
                St::Yielded(Fy::WantsStream { len }) => {
                    let n = tokio::io::copy(&mut (&mut self.io).take(len.into()), sink).await?;
                    written += n;
                    short = n < len.into();
                }
            }
        }
    }

    /// APPEND from a reader of known length. Returns (EXISTS, (UIDVALIDITY, UID)).
    pub async fn append_from(
        &mut self,
        mailbox: Mailbox<'static>,
        len: u32,
        opts: ImapMessageAppendOptions,
        src: &mut (impl AsyncRead + Unpin + Send),
    ) -> Result<ImapMessageAppendOutput, ImapClientError> {
        let mut co = ImapMessageAppendStream::new(mailbox, len, opts);
        let (mut got, mut tag, mut short) = (None::<usize>, None, false);
        loop {
            let arg: Option<&[u8]> = match (tag.as_ref(), got.take()) {
                (_, Some(n)) => Some(&self.buf[..n]),
                (Some(t), None) => Some(AsRef::<str>::as_ref(t).as_bytes()),
                _ if short => Some(&[]),
                _ => None,
            };
            let step = co.resume(&mut self.frag, arg);
            tag = None;
            match step {
                St::Complete(r) => return Ok(r?),
                St::Yielded(Ay::WantsTag) => tag = Some(self.tags.generate()),
                St::Yielded(Ay::WantsRead) => got = Some(self.fill().await?),
                St::Yielded(Ay::WantsWrite(b)) => self.io.write_all(&b).await?,
                St::Yielded(Ay::WantsStream) => {
                    short = tokio::io::copy(&mut (&mut *src).take(len.into()), &mut self.io).await? < len.into();
                }
            }
        }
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

/// The region goes into the host that gets the password, so only the three WorkMail regions pass.
pub fn workmail_host(region: &str) -> Option<String> {
    matches!(region, "us-east-1" | "us-west-2" | "eu-west-1").then(|| format!("imap.mail.{region}.awsapps.com"))
}

/// Signed in to a WorkMail mailbox: port 993, TLS checked against the trust store of the system.
pub async fn workmail(region: &str, account: &str, password: &str) -> Result<Imap<TlsStream<TcpStream>>, Box<dyn std::error::Error>> {
    let host = workmail_host(region).ok_or("LIVE_WORKMAIL_REGION must be us-east-1, us-west-2 or eu-west-1")?;
    let addr = tokio::net::lookup_host((host.as_str(), 993)).await?.next().ok_or("the host has no address")?;
    let mut c = Imap::new(crate::tls::connect(&host, addr, Arc::new(crate::tls::system_config()?)).await?, 32 << 20);
    c.greeting().await?;
    c.login(account, password, Default::default()).await?;
    Ok(c)
}

/// The text of an error. For a refusal by the server: the command, NO, BAD or BYE, and the response code.
/// The server's own words are left out, because they can name the mailbox.
pub fn describe(e: &(dyn std::error::Error + 'static)) -> String {
    let text = e.to_string();
    let Some(imap) = e.downcast_ref::<ImapClientError>() else { return text };
    let Some((command, rest)) = text.split_once(" failed: ") else { return text };
    let Some(kind @ ("NO" | "BAD" | "BYE")) = rest.split(' ').next() else { return text };
    // The first word only: a code can carry arguments, a referral URL for one.
    let code = imap.status().and_then(|s| s.code_bytes()).and_then(|c| {
        String::from_utf8_lossy(&c).split_whitespace().next().map(|w| format!(" [{w}]"))
    });
    format!("{command} {kind}{}", code.unwrap_or_default())
}
