//! Sign-in as a service account that acts for one mailbox (domain-wide delegation).

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use emaigrator_core::{ErrorClass, MailError, Side};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::{
    Method, Request, Url,
    header::{CONTENT_TYPE, HeaderValue},
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::{sync::Mutex, time::Instant};

use super::{config, mail_error};
use crate::{BaseUrls, Endpoint, Pacer, Rates, http::Http};

/// Who may read the signed request. Never the `token_uri` of the key file (MAIL-NEW-6).
const AUDIENCE: &str = "https://oauth2.googleapis.com/token";
/// Google allows one hour.
const LIFE: u64 = 3600;
/// A token is not used in its last minute.
const MARGIN: Duration = Duration::from_mins(1);

/// What the program asks for at each side, and nothing wider (G-89).
pub fn scope(side: Side) -> &'static str {
    match side {
        Side::From => "https://www.googleapis.com/auth/gmail.readonly",
        Side::To => {
            "https://www.googleapis.com/auth/gmail.insert https://www.googleapis.com/auth/gmail.labels https://www.googleapis.com/auth/gmail.readonly"
        }
    }
}

/// The addresses in the file are ignored on purpose.
#[derive(Deserialize)]
struct KeyFile {
    #[serde(rename = "type")]
    kind: String,
    client_email: String,
    private_key_id: String,
    private_key: SecretString,
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    sub: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
}

#[derive(Deserialize)]
struct Granted {
    access_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
struct Refused {
    error: String,
}

struct Token {
    /// `Bearer` and the token.
    header: HeaderValue,
    until: Instant,
}

/// One mailbox, one side and the key. No `Debug`.
pub(super) struct SignIn {
    http: Arc<Http>,
    /// Not the one of the mailbox: that one counts units, and a token costs none.
    pacer: Arc<Pacer>,
    address: Url,
    email: String,
    key_id: String,
    key: EncodingKey,
    mailbox: String,
    scope: &'static str,
    /// Locked during the request, so that all who wait use the new token.
    token: Mutex<Option<Token>>,
}

impl SignIn {
    /// Sends nothing. The error says nothing about the file: a parser would quote it.
    pub fn new(
        http: Arc<Http>,
        urls: &BaseUrls,
        at: &Endpoint,
        side: Side,
    ) -> Result<Self, MailError> {
        let file: KeyFile = serde_json::from_str(at.credential.secret.expose_secret())
            .ok()
            .filter(|file: &KeyFile| file.kind == "service_account")
            .filter(|file| !file.client_email.is_empty() && !file.private_key_id.is_empty())
            .ok_or_else(config)?;
        let key = EncodingKey::from_rsa_pem(file.private_key.expose_secret().as_bytes());
        Ok(Self {
            http,
            pacer: Pacer::new(Rates {
                requests_per_second: f64::INFINITY,
                burst: f64::INFINITY,
                bytes_per_second: f64::INFINITY,
                byte_burst: f64::INFINITY,
                open: 1,
            }),
            address: Url::parse(&urls.google_token).map_err(|_| config())?,
            email: file.client_email,
            key_id: file.private_key_id,
            key: key.map_err(|_| config())?,
            mailbox: at.mailbox.as_str().to_owned(),
            scope: scope(side),
            token: Mutex::default(),
        })
    }

    /// The value of `Authorization`. `refused` is the one that got a 401: it is not given again.
    pub async fn token(&self, refused: Option<&HeaderValue>) -> Result<HeaderValue, MailError> {
        let mut kept = self.token.lock().await;
        if let Some(token) = &*kept
            && token.until > Instant::now()
            && Some(&token.header) != refused
        {
            return Ok(token.header.clone());
        }
        let token = kept.insert(self.request().await?);
        Ok(token.header.clone())
    }

    fn signed(&self) -> Option<SecretString> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.key_id.clone());
        let claims = Claims {
            iss: &self.email,
            sub: &self.mailbox,
            scope: self.scope,
            aud: AUDIENCE,
            iat: now,
            exp: now + LIFE,
        };
        let signed = jsonwebtoken::encode(&header, &claims, &self.key).ok()?;
        Some(signed.into())
    }

    async fn request(&self) -> Result<Token, MailError> {
        // A key can be damaged and still look like one until it signs.
        let signed = self.signed().ok_or_else(config)?;
        let mut request = Request::new(Method::POST, self.address.clone());
        let form = HeaderValue::from_static("application/x-www-form-urlencoded");
        request.headers_mut().insert(CONTENT_TYPE, form);
        // The three parts are base64url, so nothing in them needs an escape.
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={}",
            signed.expose_secret()
        );
        *request.body_mut() = Some(body.into());

        let unavailable = || mail_error(ErrorClass::Unavailable, "gmail:token:unavailable");
        let Ok(reply) = self.http.send(&self.pacer, request).await else {
            let error = unavailable();
            tracing::debug!(code = %error.code, "no answer to a sign-in");
            return Err(error);
        };
        let error = match reply.status {
            200 => {
                let granted = serde_json::from_slice(&reply.body).ok();
                return granted.as_ref().and_then(token).ok_or_else(unavailable);
            }
            // "Try later" is no refusal.
            408 | 429 => unavailable(),
            // A body that broke off is empty too. It does not say that the key is wrong.
            400..500 if reply.body.is_empty() => unavailable(),
            400..500 => {
                let refused = serde_json::from_slice::<Refused>(&reply.body);
                let error = refused.map_or_default(|refused| refused.error);
                if error == "temporarily_unavailable" {
                    unavailable()
                } else {
                    let known = [
                        "invalid_client",
                        "unauthorized_client",
                        "invalid_grant",
                        "invalid_scope",
                        "access_denied",
                    ];
                    let known = known.into_iter().find(|known| *known == error);
                    let code = format!("gmail:token:{}", known.unwrap_or("refused"));
                    mail_error(ErrorClass::Fatal, &code)
                }
            }
            _ => unavailable(),
        };
        tracing::debug!(status = reply.status, code = %error.code, "no token");
        Err(error)
    }
}

fn token(granted: &Granted) -> Option<Token> {
    let mut header = HeaderValue::from_str(&format!("Bearer {}", granted.access_token)).ok()?;
    header.set_sensitive(true);
    // A day at most: a moment too far away cannot be added.
    let life = Duration::from_secs(granted.expires_in.min(86_400));
    Some(Token {
        header,
        until: Instant::now() + life.saturating_sub(MARGIN),
    })
}
