//! One Gmail mailbox, through the Gmail API v1.

mod auth;
mod destination;
mod source;

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use emaigrator_core::{AuthMethod, ErrorClass, ErrorCode, MailError, Side};
use reqwest::{
    Method, Request, Url,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub use auth::scope;
pub(crate) use destination::{GmailDestination, Session};
pub(crate) use source::GmailSource;

use self::auth::SignIn;
use crate::{
    BaseUrls, ConnectionSpec, Endpoint, Pacer,
    http::{Http, NoAnswer, Reply},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Call {
    Profile,
    Labels,
    History,
    CreateLabel,
    List,
    Metadata,
    Raw,
    Import,
}

/// Quota units of one request. A mailbox has 6,000 a minute
/// (<https://developers.google.com/workspace/gmail/api/reference/quota>).
pub fn cost(call: Call) -> u32 {
    match call {
        Call::Profile | Call::Labels => 1,
        Call::History => 2,
        Call::CreateLabel | Call::List => 5,
        Call::Metadata => 20,
        Call::Raw => 60,
        Call::Import => 25,
    }
}

/// One request with its whole answer. A message comes in one piece, and 50 MB take long on a slow
/// line.
pub(crate) const WHOLE: Duration = Duration::from_mins(30);

/// Signs in, counts units and names the errors. No `Debug`: it holds the key.
struct Client {
    http: Arc<Http>,
    pacer: Arc<Pacer>,
    sign_in: SignIn,
    /// The address of the mailbox in the API, without a `/` at the end and without its name.
    mailbox: String,
    /// The same for a request with a message in it.
    upload: String,
}

impl Client {
    /// Sends nothing. A setting that is missing or of another provider is `gmail:config`.
    fn new(
        http: Arc<Http>,
        pacer: Arc<Pacer>,
        urls: &BaseUrls,
        at: &Endpoint,
        side: Side,
    ) -> Result<Self, MailError> {
        let (ConnectionSpec::Gmail { .. }, AuthMethod::GmailServiceAccountDwd) =
            (&at.spec, at.credential.auth)
        else {
            return Err(config());
        };
        Ok(Self {
            sign_in: SignIn::new(Arc::clone(&http), urls, at, side)?,
            http,
            pacer,
            // The token names the mailbox, so the address of a person stands in no request.
            mailbox: format!("{}/gmail/v1/users/me", urls.google),
            upload: format!("{}/upload/gmail/v1/users/me", urls.google),
        })
    }

    /// `path` begins with `/`. Values in it go through `encode`.
    async fn get(&self, call: Call, path: &str) -> Result<Reply, MailError> {
        let url = Url::parse(&format!("{}{path}", self.mailbox)).map_err(|_| config())?;
        let get = || Request::new(Method::GET, url.clone());
        self.signed(call, get, |request| {
            self.http.send_units(&self.pacer, cost(call), request)
        })
        .await
    }

    async fn create_label(&self, name: &str) -> Result<Reply, MailError> {
        let url = Url::parse(&format!("{}/labels", self.mailbox)).map_err(|_| config())?;
        // The reference of Google names no default for these two.
        let body = json!({
            "name": name,
            "messageListVisibility": "show",
            "labelListVisibility": "labelShow",
        });
        let body = body.to_string();
        let post = || {
            let mut request = Request::new(Method::POST, url.clone());
            let kind = HeaderValue::from_static("application/json; charset=UTF-8");
            request.headers_mut().insert(CONTENT_TYPE, kind);
            *request.body_mut() = Some(body.clone().into());
            request
        };
        let call = Call::CreateLabel;
        self.signed(call, post, |request| {
            self.http.send_units(&self.pacer, cost(call), request)
        })
        .await
    }

    /// `about` stands in front of the message, whose bytes go out as they are and are not copied.
    async fn import(&self, about: &Value, message: &Bytes) -> Result<Reply, MailError> {
        let query = "uploadType=multipart&internalDateSource=dateHeader&neverMarkSpam=true";
        let url = format!("{}/messages/import?{query}", self.upload);
        let url = Url::parse(&url).map_err(|_| config())?;
        // Nobody who writes a message can know it, so none ends too early.
        let mut random = [0; 16];
        aws_lc_rs::rand::fill(&mut random).map_err(|_| config())?;
        let boundary = format!("{:032x}", u128::from_ne_bytes(random));
        let kind = format!("multipart/related; boundary={boundary}");
        let kind = HeaderValue::from_str(&kind).map_err(|_| config())?;
        let head = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{about}\r\n\
             --{boundary}\r\nContent-Type: message/rfc822\r\n\r\n"
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let parts = [head.into(), message.clone(), tail.into()];
        let post = || {
            let mut request = Request::new(Method::POST, url.clone());
            request.headers_mut().insert(CONTENT_TYPE, kind.clone());
            request
        };
        let call = Call::Import;
        self.signed(call, post, |request| {
            let parts = parts.to_vec();
            self.http.upload(&self.pacer, cost(call), request, parts)
        })
        .await
    }

    /// Sends once, renews the token once on 401, turns a bad status into a `MailError`.
    async fn signed<F>(
        &self,
        call: Call,
        make: impl Fn() -> Request,
        send: impl Fn(Request) -> F,
    ) -> Result<Reply, MailError>
    where
        F: Future<Output = Result<Reply, NoAnswer>>,
    {
        let mut refused = None;
        loop {
            let token = self.sign_in.token(refused.as_ref()).await?;
            let mut request = make();
            *request.timeout_mut() = Some(WHOLE);
            request.headers_mut().insert(AUTHORIZATION, token.clone());
            let reply = send(request).await.map_err(|none| {
                let error = no_answer(none);
                tracing::debug!(?call, code = %error.code, "no answer");
                error
            })?;
            if (200..300).contains(&reply.status) {
                return Ok(reply);
            }
            let mut error = failure(&reply);
            // Of a label it says that the name is there. Of a message it says nothing.
            if (call, reply.status) == (Call::Import, 409) {
                let retry_after = reply.retry_after;
                error.class = ErrorClass::Transient { retry_after };
            }
            tracing::debug!(?call, status = reply.status, code = %error.code, "no use for this answer");
            // The other throttles are known by their status alone, and `Http` tells the pacer.
            if reply.status == 403
                && let ErrorClass::Throttled { retry_after } = error.class
            {
                self.pacer.throttled(retry_after);
            }
            if reply.status != 401 || refused.is_some() {
                return Err(error);
            }
            refused = Some(token);
        }
    }
}

fn mail_error(class: ErrorClass, code: &str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

fn config() -> MailError {
    mail_error(ErrorClass::Fatal, "gmail:config")
}

fn no_answer(none: NoAnswer) -> MailError {
    let transient = ErrorClass::Transient { retry_after: None };
    match none {
        NoAnswer::HostRefused => config(),
        NoAnswer::Connect => mail_error(ErrorClass::Unavailable, "gmail:connect-failed"),
        NoAnswer::Timeout => mail_error(transient, "gmail:timeout"),
        NoAnswer::Lost => mail_error(transient, "gmail:connection-lost"),
    }
}

/// Google's word for what is wrong. Its text is never read: it can hold an address.
fn reason(reply: &Reply) -> Option<String> {
    #[derive(Deserialize)]
    struct Answer {
        error: Inner,
    }
    #[derive(Deserialize)]
    struct Inner {
        errors: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        reason: String,
    }
    let answer: Answer = serde_json::from_slice(&reply.body).ok()?;
    let reason = answer.error.errors.into_iter().next()?.reason;
    // One word. Any other text could name somebody.
    let is_word =
        (1..=64).contains(&reason.len()) && reason.bytes().all(|b| b.is_ascii_alphabetic());
    is_word.then_some(reason)
}

/// The class of a bad answer. The order of the rules counts.
fn failure(reply: &Reply) -> MailError {
    /// The last two are the limits of a day.
    const LIMITS: [&str; 4] = [
        "rateLimitExceeded",
        "userRateLimitExceeded",
        "quotaExceeded",
        "dailyLimitExceeded",
    ];
    let (status, retry_after) = (reply.status, reply.retry_after);
    let reason = reason(reply);
    let named = |default: &str| {
        let reason = reason.as_deref().unwrap_or(default);
        format!("gmail:{status}:{reason}")
    };
    let is_limit = reason.as_deref().is_some_and(|r| LIMITS.contains(&r));
    let throttled = |retry_after| ErrorClass::Throttled { retry_after };
    match status {
        429 => mail_error(throttled(retry_after), &named("rateLimitExceeded")),
        503 if retry_after.is_some() => mail_error(throttled(retry_after), &named("backendError")),
        408 | 500.. => mail_error(
            ErrorClass::Transient { retry_after },
            &named("backendError"),
        ),
        401 => mail_error(ErrorClass::Fatal, &named("authError")),
        // Google sends nobody elsewhere, but a proxy does. No redirect is followed.
        ..=399 => no_answer(NoAnswer::Connect),
        // A body that broke off is empty too. A throttle must not count as a refusal.
        _ if reply.body.is_empty() => no_answer(NoAnswer::Lost),
        403 if is_limit => mail_error(throttled(retry_after), &named("forbidden")),
        403 => mail_error(ErrorClass::Fatal, &named("forbidden")),
        // Gmail is switched off for this person: no other request will do better.
        400 if reason.as_deref() == Some("failedPrecondition") => {
            mail_error(ErrorClass::Fatal, &named("refused"))
        }
        _ => mail_error(ErrorClass::Rejected, &named("refused")),
    }
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderMap;

    use super::*;

    /// The wait that the server names is kept. Without one the runner guesses, also at the limit of a day.
    #[test]
    fn a_wait_of_the_server_reaches_the_runner() {
        let seven = Duration::from_secs(7);
        let transient = |retry_after| ErrorClass::Transient { retry_after };
        let throttled = |retry_after| ErrorClass::Throttled { retry_after };
        for (status, reason, with, without) in [
            (408, "timeout", transient(Some(seven)), transient(None)),
            (500, "backendError", transient(Some(seven)), transient(None)),
            (503, "backendError", throttled(Some(seven)), transient(None)),
            (
                429,
                "rateLimitExceeded",
                throttled(Some(seven)),
                throttled(None),
            ),
            (
                403,
                "rateLimitExceeded",
                throttled(Some(seven)),
                throttled(None),
            ),
            (
                403,
                "quotaExceeded",
                throttled(Some(seven)),
                throttled(None),
            ),
            (
                403,
                "dailyLimitExceeded",
                throttled(Some(seven)),
                throttled(None),
            ),
        ] {
            for (retry_after, class) in [(Some(seven), with), (None, without)] {
                let body = format!(r#"{{"error":{{"errors":[{{"reason":"{reason}"}}]}}}}"#);
                let error = failure(&Reply {
                    status,
                    retry_after,
                    headers: HeaderMap::new(),
                    body: body.into(),
                });
                let code = format!("gmail:{status}:{reason}");
                assert_eq!((error.class, error.code.as_str()), (class, &*code));
            }
        }
        for none in [NoAnswer::Timeout, NoAnswer::Lost] {
            assert_eq!(no_answer(none).class, transient(None));
        }
    }
}
