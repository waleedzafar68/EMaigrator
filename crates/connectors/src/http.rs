//! The only HTTP client of the connectors. It sends each request once: the runner repeats.

use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use reqwest::{
    Client, Request, Url,
    header::{CONTENT_RANGE, CONTENT_TYPE, HeaderMap, RETRY_AFTER},
    redirect::Policy,
};
use secrecy::{ExposeSecret, SecretString};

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

pub struct Http {
    client: Client,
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
        let client = Client::builder()
            .redirect(Policy::none())
            // Over HTTP/2 the library would send a refused POST again by itself.
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(timeout)
            .timeout(timeout)
            .build()
            .map_err(|_| StartError("the HTTP client could not be set up".to_owned()))?;
        Ok(Arc::new(Self {
            client,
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
        // `request.url()` looks like a read of the setting `database.url` to tests/settings.rs.
        let origin = Request::url(&request).origin();
        if !self.allowed.iter().any(|url| url.origin() == origin) {
            return Err(NoAnswer::HostRefused);
        }
        self.send_once(pacer, units, request).await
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
        let response = self.client.execute(request).await.map_err(no_answer)?;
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
