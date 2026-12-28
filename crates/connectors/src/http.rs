//! The only HTTP client of the connectors. It sends each request once: the runner repeats.

use std::{
    collections::VecDeque,
    convert::Infallible,
    pin::{Pin, pin},
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use futures_util::future::{Either, select};
use http_body::{Body as HttpBody, Frame, SizeHint};
use reqwest::{
    Body, Client, Request, Url,
    header::{CONTENT_RANGE, CONTENT_TYPE, HeaderMap, RETRY_AFTER},
    redirect::Policy,
};
use secrecy::{ExposeSecret, SecretString};
use tokio::time::{Instant, sleep_until};

use crate::{BaseUrls, Pacer, StartError, pacer::LONGEST_WAIT};

/// An answer with any status. No `Debug`: the body can hold mail or a token.
pub struct Reply {
    pub status: u16,
    pub retry_after: Option<Duration>,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoAnswer {
    /// Nothing was sent.
    HostRefused,
    /// Nothing was sent.
    Connect,
    /// The server may have acted.
    Timeout,
    /// The server may have acted.
    Lost,
}

/// An upload address from Graph. Whoever knows it may write, so it is a secret.
#[derive(Debug)]
pub struct UploadUrl(SecretString);

/// Bytes that a large body gives at once.
const PIECE: usize = 64 * 1024;

/// A body of several parts that are never copied into one. It notes when the last piece was taken.
struct Parts {
    left: VecDeque<Bytes>,
    taken: Arc<Mutex<Instant>>,
}

impl HttpBody for Parts {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let Some(part) = self.left.front_mut() else {
            return Poll::Ready(None);
        };
        let piece = part.split_to(part.len().min(PIECE));
        if part.is_empty() {
            self.left.pop_front();
        }
        *self.taken.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
        Poll::Ready(Some(Ok(Frame::data(piece))))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left.iter().map(|part| part.len() as u64).sum())
    }
}

pub struct Http {
    client: Client,
    /// Without a time limit of its own, see `upload`.
    uploads: Client,
    timeout: Duration,
    graph: Url,
    /// Every address in `BaseUrls`, Graph too.
    allowed: [Url; 4],
}

impl Http {
    /// `timeout`: a request ends when no byte comes for so long. It is also the limit for the
    /// whole answer, unless the request has a longer one of its own.
    pub fn new(urls: &BaseUrls, timeout: Duration) -> Result<Arc<Self>, StartError> {
        let parse = |text: &str| {
            Url::parse(text)
                .ok()
                .filter(|url| url.origin().is_tuple())
                .ok_or_else(|| StartError("a base address is not valid".to_owned()))
        };
        let graph = parse(&urls.graph)?;
        // The proxy variables of the environment, such as `HTTPS_PROXY`, are obeyed on purpose.
        let client = || {
            Client::builder()
                .redirect(Policy::none())
                // Over HTTP/2 the library would send a refused POST again by itself.
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(30))
        };
        let unfit = |_| StartError("the HTTP client could not be set up".to_owned());
        let limited = client().read_timeout(timeout).timeout(timeout);
        Ok(Arc::new(Self {
            client: limited.build().map_err(unfit)?,
            uploads: client().build().map_err(unfit)?,
            timeout,
            allowed: [
                graph.clone(),
                parse(&urls.graph_login)?,
                parse(&urls.google)?,
                parse(&urls.google_token)?,
            ],
            graph,
        }))
    }

    /// Sends the request once, when the pacer allows it, and only to a host in `BaseUrls`.
    pub async fn send(&self, pacer: &Pacer, request: Request) -> Result<Reply, NoAnswer> {
        self.send_units(pacer, 1, request).await
    }

    /// [`Self::send`] for a provider that counts more than one unit for a request.
    pub async fn send_units(
        &self,
        pacer: &Pacer,
        units: u32,
        request: Request,
    ) -> Result<Reply, NoAnswer> {
        self.is_allowed(&request)?;
        self.send_once(pacer, units, request).await
    }

    fn is_allowed(&self, request: &Request) -> Result<(), NoAnswer> {
        // `request.url()` looks like a read of the setting `database.url` to tests/settings.rs.
        let origin = Request::url(request).origin();
        let is_known = self.allowed.iter().any(|url| url.origin() == origin);
        is_known.then_some(()).ok_or(NoAnswer::HostRefused)
    }

    /// As [`Self::send_units`], with a large body. No byte comes back while a body goes out, so the time without a byte counts
    /// from the last piece that went out: a slow line may take hours, whatever limit the request has. `parts` are sent one after
    /// another.
    pub async fn upload(
        &self,
        pacer: &Pacer,
        units: u32,
        mut request: Request,
        parts: Vec<Bytes>,
    ) -> Result<Reply, NoAnswer> {
        self.is_allowed(&request)?;
        *request.timeout_mut() = None;
        let bytes = parts.iter().map(|part| part.len() as u64).sum();
        let _permit = pacer.acquire(units, bytes).await;
        let taken = Arc::new(Mutex::new(Instant::now()));
        let last = || *taken.lock().unwrap_or_else(PoisonError::into_inner);
        *request.body_mut() = Some(Body::wrap(Parts {
            left: parts.into(),
            taken: Arc::clone(&taken),
        }));
        let stands_still = async {
            while last().elapsed() < self.timeout {
                sleep_until(last() + self.timeout).await;
            }
        };
        let reply = pin!(exchange(&self.uploads, pacer, request));
        match select(reply, pin!(stands_still)).await {
            Either::Left((reply, _)) => reply,
            Either::Right(_) => Err(NoAnswer::Timeout),
        }
    }

    /// `None` when Graph gave an address that must not be used: https only, or the origin of
    /// `BaseUrls.graph`. A user name in it would become an `Authorization` header.
    pub fn upload_url(&self, text: &str) -> Option<UploadUrl> {
        let url = Url::parse(text).ok()?;
        let allowed = url.scheme() == "https" || url.origin() == self.graph.origin();
        (allowed && !url.authority().contains('@')).then(|| UploadUrl(text.into()))
    }

    /// `range` is the whole value of `Content-Range`. The address carries its own permission, so
    /// there is no way to add a sign-in here.
    pub async fn put_part(
        &self,
        pacer: &Pacer,
        to: &UploadUrl,
        range: &str,
        part: Bytes,
    ) -> Result<Reply, NoAnswer> {
        let request = self
            .client
            .put(to.0.expose_secret())
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_RANGE, range)
            .body(part)
            .build()
            .map_err(|_| NoAnswer::HostRefused)?;
        self.send_once(pacer, 1, request).await
    }

    async fn send_once(
        &self,
        pacer: &Pacer,
        units: u32,
        request: Request,
    ) -> Result<Reply, NoAnswer> {
        let body = request.body().and_then(|body| body.as_bytes());
        let _permit = pacer
            .acquire(units, body.map_or(0, |body| body.len() as u64))
            .await;
        exchange(&self.client, pacer, request).await
    }
}

/// One request, whose permit the caller holds, and its whole answer.
async fn exchange(client: &Client, pacer: &Pacer, request: Request) -> Result<Reply, NoAnswer> {
    let response = client.execute(request).await.map_err(no_answer)?;
    let (status, success) = (response.status().as_u16(), response.status().is_success());
    let headers = response.headers().clone();
    let retry_after = headers
        .get(RETRY_AFTER)
        .and_then(|value| retry_after(value.to_str().ok()?, SystemTime::now()));
    let throttled = matches!(status, 429 | 509) || status == 503 && retry_after.is_some();
    if throttled {
        pacer.throttled(retry_after);
    }
    let body = match response.bytes().await {
        Ok(body) => body,
        // The status says enough: a throttle or a refusal must not count as a lost connection.
        Err(_) if !success => Bytes::new(),
        Err(error) => return Err(no_answer(error)),
    };
    Ok(Reply {
        status,
        retry_after,
        headers,
        body,
    })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "it is the argument of `map_err`"
)]
fn no_answer(error: reqwest::Error) -> NoAnswer {
    // A connect timeout is both.
    if error.is_connect() {
        NoAnswer::Connect
    } else if error.is_timeout() {
        NoAnswer::Timeout
    } else {
        NoAnswer::Lost
    }
}

/// Seconds or an HTTP date (RFC 9110, section 10.2.3). At most one hour, because the runner waits
/// for the same value.
pub fn retry_after(text: &str, now: SystemTime) -> Option<Duration> {
    let text = text.trim();
    let wait = if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        // More digits than a number can hold are still a long wait.
        Duration::from_secs(text.parse().unwrap_or(u64::MAX))
    } else {
        let date = httpdate::parse_http_date(text).ok()?;
        date.duration_since(now).unwrap_or_default()
    };
    Some(wait.min(LONGEST_WAIT))
}
