//! One Microsoft 365 mailbox, through Microsoft Graph v1.0.

mod auth;
mod folders;
mod source;
mod write;

use std::{
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use emaigrator_core::{
    Attachments, AuthMethod, DestEntry, DestId, ErrorClass, ErrorCode, Folder, FolderPath,
    MailDestination, MailError, Part, WriteJournal, WriteRequest, Written,
};
use futures_core::stream::BoxStream;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{
    Method, Request, Url,
    header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue},
};
use secrecy::ExposeSecret;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::Mutex;

pub use auth::Tokens;
pub(crate) use source::visible;

use self::{auth::SignIn, folders::Tree, source::Listings, write::Drafts};
use crate::{
    BaseUrls, ConnectionSpec, Endpoint, Pacer, Waits,
    gmail::WHOLE,
    http::{Http, NoAnswer, Reply},
};

/// One open mailbox. No `Debug`: it holds the address and the secret.
pub struct GraphMailbox {
    http: Arc<Http>,
    pacer: Arc<Pacer>,
    sign_in: SignIn,
    /// The only host that gets the token.
    graph: Url,
    /// The address of the mailbox in Graph, without a `/` at the end.
    mailbox: String,
    /// The folders, once they are read.
    tree: Mutex<Option<Tree>>,
    drafts: StdMutex<Drafts>,
    listings: StdMutex<Listings>,
    pub(crate) waits: Waits,
}

enum Body {
    Empty,
    Json(Value),
    Text(String),
}

impl GraphMailbox {
    /// Sends nothing. A setting that is missing or of another provider is `graph:config`.
    pub fn new(
        http: Arc<Http>,
        tokens: Arc<Tokens>,
        pacer: Arc<Pacer>,
        urls: &BaseUrls,
        at: &Endpoint,
    ) -> Result<Self, MailError> {
        let (
            ConnectionSpec::Graph {
                tenant_id,
                client_id,
                ..
            },
            AuthMethod::GraphAppOAuth,
        ) = (&at.spec, at.credential.auth)
        else {
            return Err(config());
        };
        let secret = &at.credential.secret;
        let needed = [tenant_id, client_id, secret.expose_secret()];
        if needed.iter().any(|text| text.trim().is_empty()) {
            return Err(config());
        }
        Ok(Self {
            http,
            pacer,
            sign_in: SignIn::new(tokens, tenant_id, client_id, secret.clone()),
            graph: Url::parse(&urls.graph).map_err(|_| config())?,
            mailbox: format!("{}/v1.0/users/{}", urls.graph, encode(at.mailbox.as_str())),
            tree: Mutex::default(),
            drafts: StdMutex::default(),
            listings: StdMutex::default(),
            waits: Waits::default(),
        })
    }

    /// Adds the token and `Prefer: IdType="ImmutableId"`, sends once, renews the token once on 401, turns a bad status into a `MailError`.
    ///
    /// `path` begins with `/` and follows the mailbox, or is a next link as Graph gave it. Ids and
    /// other values in it go through `encode`.
    ///
    /// The pacer serves first come, first served: a waiting call that is kept but no longer polled
    /// blocks every other request of this mailbox. Drop it before the next request.
    async fn call(&self, method: Method, path: &str, body: Body) -> Result<Reply, MailError> {
        let address = if path.starts_with('/') {
            format!("{}{path}", self.mailbox)
        } else {
            path.to_owned()
        };
        // `Http` lets the sign-in host pass too, and the token is not for that one. A user name in
        // the address would be a sign-in of its own.
        let url = Url::parse(&address)
            .ok()
            .filter(|url| url.origin() == self.graph.origin() && !url.authority().contains('@'))
            .ok_or_else(|| no_answer(NoAnswer::HostRefused))?;
        let body = match body {
            Body::Empty => None,
            Body::Json(json) => Some(("application/json", Bytes::from(json.to_string()))),
            Body::Text(text) => Some(("text/plain", Bytes::from(text))),
        };
        let mut refused = None;
        loop {
            let token = self.sign_in.token(refused.as_ref()).await?;
            let mut request = Request::new(method.clone(), url.clone());
            if path.ends_with("/$value") {
                *request.timeout_mut() = Some(WHOLE);
            }
            let headers = request.headers_mut();
            headers.insert(AUTHORIZATION, token.clone());
            let immutable = HeaderValue::from_static("IdType=\"ImmutableId\"");
            headers.insert("prefer", immutable);
            if let Some((kind, bytes)) = &body {
                headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
                *request.body_mut() = Some(bytes.clone().into());
            } else if method == Method::POST {
                // The library leaves it out over HTTP/1.1, and RFC 9110, section 8.6, asks for it.
                headers.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
            }
            let reply = self.http.send(&self.pacer, request).await.map_err(|none| {
                let error = no_answer(none);
                tracing::debug!(%method, code = %error.code, "no answer");
                error
            })?;
            if (200..300).contains(&reply.status) {
                return Ok(reply);
            }
            let error = failure(
                reply.status,
                error_code(&reply).as_deref(),
                reply.retry_after,
            );
            tracing::debug!(%method, status = reply.status, code = %error.code, "no use for this answer");
            if reply.status != 401 || refused.is_some() {
                return Err(error);
            }
            refused = Some(token);
        }
    }
}

impl GraphMailbox {
    /// Asks whether the app may write, without writing: Graph cannot create a folder without a
    /// name. It answers 403 without the right and 400 with it. `read_before` are all folders of
    /// the mailbox, or `None` when not all of them were read.
    pub(crate) async fn may_write(&self, read_before: Option<&[Folder]>) -> Result<(), MailError> {
        let body = Body::Json(json!({ "displayName": "" }));
        // shortcut: this also warns when the time ends while the request still waits for the
        // pacer. Telling that apart takes a hook in `Http`.
        let mut left = Left(true);
        match self.call(Method::POST, "/mailFolders", body).await {
            // Not expected. The right is there all the same.
            Ok(reply) => {
                left.0 = !self.remove_made(&reply, read_before).await;
                Ok(())
            }
            Err(error) => {
                left.0 = may_have_acted(&error);
                // Only a 400 that says what it refused, and that is not the right or the mailbox,
                // proves the right. When fact M15 is known, exactly one code is left here.
                match error.code.as_str().strip_prefix("graph:400:") {
                    Some(code) if code != "unknown" && !refuses_the_right(code) => Ok(()),
                    Some(_) => {
                        tracing::warn!(code = %error.code, "the write check proves nothing");
                        Err(mail_error(ErrorClass::Fatal, "graph:write-check-failed"))
                    }
                    None => Err(error),
                }
            }
        }
    }

    /// Removes what the write check made, but only what is surely new: deleting a folder of the
    /// user would be far worse than leaving an empty one. Says whether it did.
    async fn remove_made(&self, reply: &Reply, read_before: Option<&[Folder]>) -> bool {
        #[derive(Deserialize)]
        struct Made {
            id: String,
        }
        let made = (reply.status == 201).then(|| read::<Made>(reply).ok());
        // A word of letters is the fixed name of a folder, as `inbox`, and no id.
        let new = made.flatten().map(|made| made.id).filter(|id| {
            !id.bytes().all(|b| b.is_ascii_alphabetic())
                && !matches!(id.as_str(), "." | "..")
                && read_before.is_some_and(|all| !all.iter().any(|folder| folder.native == *id))
        });
        let Some(id) = new else {
            return false;
        };
        let path = format!("/mailFolders/{}", encode(&id));
        self.call(Method::DELETE, &path, Body::Empty).await.is_ok()
    }
}

/// Whether a request that ended in this error may have been carried out. Not after a 3xx or a 4xx,
/// and not when nothing was sent.
fn may_have_acted(error: &MailError) -> bool {
    let code = error.code.as_str();
    matches!(
        code,
        "graph:timeout" | "graph:connection-lost" | "graph:over-quota"
    ) || code.starts_with("graph:5")
}

/// Warns when it goes while the folder of the test may still be there, also when the caller gives
/// up in the middle.
struct Left(bool);

impl Drop for Left {
    fn drop(&mut self) {
        if self.0 {
            tracing::warn!(
                code = "graph:test-folder-left",
                "an empty folder may be left in the mailbox"
            );
        }
    }
}

/// Error codes that speak of the mailbox, not of one request.
const OF_THE_MAILBOX: [&str; 4] = [
    "ErrorInvalidUser",
    "ErrorNonExistentMailbox",
    "MailboxNotEnabledForRESTAPI",
    "MailboxNotSupportedForRESTAPI",
];

fn refuses_the_right(code: &str) -> bool {
    let denied = ["ErrorAccessDenied", "Authorization_RequestDenied"];
    let mut refusals = denied.into_iter().chain(OF_THE_MAILBOX);
    refusals.any(|refusal| refusal.eq_ignore_ascii_case(code))
}

#[async_trait]
impl MailDestination for GraphMailbox {
    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        self.list_folders().await
    }

    async fn ensure_folder(&self, path: &FolderPath) -> Result<Folder, MailError> {
        self.ensure_folder(path).await
    }

    async fn write(
        &self,
        to: &Folder,
        request: WriteRequest<'_>,
        journal: &dyn WriteJournal,
    ) -> Result<Written, MailError> {
        self.write(to, request, journal).await
    }

    fn list_entries<'a>(
        &'a self,
        folder: &'a Folder,
        attachments: bool,
    ) -> BoxStream<'a, Result<DestEntry, MailError>> {
        self.list_entries(folder, attachments)
    }

    async fn add_attachments(
        &self,
        _folder: &Folder,
        at: &DestId,
        parts: Vec<Part>,
    ) -> Result<(), MailError> {
        self.add_attachments(at, &parts).await
    }

    async fn attachments_of(
        &self,
        _folder: &Folder,
        at: &DestId,
    ) -> Result<Attachments, MailError> {
        self.files_of(&at.0).await.map(Attachments::Known)
    }
}

fn mail_error(class: ErrorClass, code: &str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

fn config() -> MailError {
    mail_error(ErrorClass::Fatal, "graph:config")
}

/// One segment of a path or one value of a query.
pub(crate) fn encode(text: &str) -> String {
    const SPECIAL: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    utf8_percent_encode(text, SPECIAL).to_string()
}

/// An answer that cannot be read is as good as a lost one.
fn read<T: DeserializeOwned>(reply: &Reply) -> Result<T, MailError> {
    // One broken sign in one subject does not hide the other messages of its page.
    let text = String::from_utf8_lossy(&reply.body);
    serde_json::from_str(&text).map_err(|_| no_answer(NoAnswer::Lost))
}

/// The error code of Graph. Its message is never read: it can hold the tenant or an address.
fn error_code(reply: &Reply) -> Option<String> {
    #[derive(Deserialize)]
    struct Answer {
        error: Inner,
    }
    #[derive(Deserialize)]
    struct Inner {
        code: String,
    }
    let answer: Answer = serde_json::from_slice(&reply.body).ok()?;
    Some(answer.error.code)
}

fn no_answer(none: NoAnswer) -> MailError {
    let transient = ErrorClass::Transient { retry_after: None };
    match none {
        NoAnswer::HostRefused => mail_error(ErrorClass::Fatal, "graph:host-refused"),
        NoAnswer::Connect => mail_error(ErrorClass::Unavailable, "graph:connect-failed"),
        NoAnswer::Timeout => mail_error(transient, "graph:timeout"),
        NoAnswer::Lost => mail_error(transient, "graph:connection-lost"),
    }
}

/// The class of a bad answer. The order of the rules counts.
fn failure(status: u16, code: Option<&str>, retry_after: Option<Duration>) -> MailError {
    // One word, as Graph sends it. Any other text could name somebody.
    let code = code.filter(|code| {
        code.len() <= 64
            && code.starts_with(|c: char| c.is_ascii_alphabetic())
            && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    });
    let default = match status {
        503 | 504 => "serviceUnavailable",
        _ => "unknown",
    };
    let named = format!("graph:{status}:{}", code.unwrap_or(default));
    let throttled = ErrorClass::Throttled { retry_after };
    let transient = ErrorClass::Transient { retry_after };
    match status {
        429 => mail_error(throttled, "graph:429:throttled"),
        509 => mail_error(throttled, &named),
        503 if retry_after.is_some() => mail_error(throttled, &named),
        _ if status == 507 || code.is_some_and(|code| code.contains("QuotaExceeded")) => {
            mail_error(ErrorClass::Fatal, "graph:over-quota")
        }
        408 | 500.. => mail_error(transient, &named),
        401 | 403 => mail_error(ErrorClass::Fatal, &named),
        404 if code.is_some_and(|code| OF_THE_MAILBOX.contains(&code)) => {
            mail_error(ErrorClass::Fatal, &named)
        }
        // Graph sends nobody elsewhere, but a proxy does. No redirect is followed.
        300..=399 => no_answer(NoAnswer::HostRefused),
        _ => mail_error(ErrorClass::Rejected, &named),
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::explain;

    use super::*;

    #[test]
    fn only_a_request_that_may_have_been_carried_out_leaves_something() {
        let acted = |code: &str| may_have_acted(&mail_error(ErrorClass::Rejected, code));
        for code in [
            "timeout",
            "connection-lost",
            "500:x",
            "503:serviceUnavailable",
            "over-quota",
        ] {
            assert!(acted(&format!("graph:{code}")), "{code}");
        }
        for code in [
            "connect-failed",
            "host-refused",
            "400:x",
            "403:x",
            "429:throttled",
            "token:x",
        ] {
            assert!(!acted(&format!("graph:{code}")), "{code}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn each_answer_has_its_class() {
        use ErrorClass::{Fatal, Rejected};
        const FULL: &str = "ErrorQuotaExceeded";
        let wait = Some(Duration::from_secs(12));
        let throttled = |retry_after| ErrorClass::Throttled { retry_after };
        let transient = |retry_after| ErrorClass::Transient { retry_after };
        let long = "x".repeat(65);
        for (status, code, wait, class, expected) in [
            (429, "ApplicationThrottled", wait, throttled(wait), "graph:429:throttled"),
            (429, FULL, None, throttled(None), "graph:429:throttled"),
            (509, "", None, throttled(None), "graph:509:unknown"),
            (503, "Busy", wait, throttled(wait), "graph:503:Busy"),
            (503, FULL, wait, throttled(wait), "graph:503:ErrorQuotaExceeded"),
            (503, "", None, transient(None), "graph:503:serviceUnavailable"),
            (504, "", wait, transient(wait), "graph:504:serviceUnavailable"),
            (507, "", None, Fatal, "graph:over-quota"),
            (507, "Other", wait, Fatal, "graph:over-quota"),
            (400, FULL, None, Fatal, "graph:over-quota"),
            (403, FULL, None, Fatal, "graph:over-quota"),
            (500, FULL, None, Fatal, "graph:over-quota"),
            (500, "Other", None, transient(None), "graph:500:Other"),
            (502, "BadGateway", None, transient(None), "graph:502:BadGateway"),
            (408, "", None, transient(None), "graph:408:unknown"),
            (404, "ErrorItemNotFound", None, Rejected, "graph:404:ErrorItemNotFound"),
            (404, "ErrorInvalidUser", None, Fatal, "graph:404:ErrorInvalidUser"),
            (403, "ErrorAccessDenied", None, Fatal, "graph:403:ErrorAccessDenied"),
            (401, "InvalidAuthenticationToken", None, Fatal, "graph:401:InvalidAuthenticationToken"),
            (409, "ErrorFolderExists", None, Rejected, "graph:409:ErrorFolderExists"),
            (302, "", None, Fatal, "graph:host-refused"),
            // Not one word, so it may name somebody.
            (413, "user@example.com", None, Rejected, "graph:413:unknown"),
            (400, "11111111", None, Rejected, "graph:400:unknown"),
            (400, "contoso.com", None, Rejected, "graph:400:unknown"),
            (400, &long, None, Rejected, "graph:400:unknown"),
        ] {
            let error = failure(status, Some(code), wait);
            assert_eq!((error.class, error.code.as_str()), (class, expected), "{status} {code}");
            assert!(explain(&error.code).is_some(), "{expected} has no rule");
        }
        assert_eq!(failure(400, None, None).code.as_str(), "graph:400:unknown");
    }

    #[test]
    fn no_answer_has_its_class() {
        let transient = ErrorClass::Transient { retry_after: None };
        for (none, class, expected) in [
            (
                NoAnswer::HostRefused,
                ErrorClass::Fatal,
                "graph:host-refused",
            ),
            (
                NoAnswer::Connect,
                ErrorClass::Unavailable,
                "graph:connect-failed",
            ),
            (NoAnswer::Timeout, transient, "graph:timeout"),
            (NoAnswer::Lost, transient, "graph:connection-lost"),
        ] {
            let error = no_answer(none);
            assert_eq!((error.class, error.code.as_str()), (class, expected));
            assert!(explain(&error.code).is_some(), "{expected} has no rule");
        }
    }
}
