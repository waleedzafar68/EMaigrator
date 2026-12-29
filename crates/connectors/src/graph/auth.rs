//! Sign-in as an app with a client secret. Tokens live in memory only.

use std::{
    collections::HashMap,
    sync::{Arc, PoisonError},
    time::Duration,
};

use emaigrator_core::{ErrorClass, MailError};
use reqwest::{
    Method, Request, Url,
    header::{CONTENT_TYPE, HeaderValue},
};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::{sync::Mutex, time::Instant};

use super::{config, encode, mail_error};
use crate::{Pacer, Rates, http::Http};

/// A token is not used in its last five minutes.
const MARGIN: Duration = Duration::from_mins(5);

/// Tenant, client id and SHA-256 of the secret: a new secret never gets the token of the old one.
type Key = (String, String, [u8; 32]);

/// The tokens of all mailboxes of this program.
pub struct Tokens {
    http: Arc<Http>,
    login: String,
    // shortcut: a slot stays until the program ends; remove old ones when a server sees thousands of secrets.
    slots: std::sync::Mutex<HashMap<Key, Arc<Slot>>>,
}

struct Slot {
    /// Not the one of a mailbox: a mailbox that waits for an hour must not hold back the sign-in of the others.
    pacer: Arc<Pacer>,
    /// Locked during the request, so that all who wait use the new token.
    token: Mutex<Option<Token>>,
}

struct Token {
    /// `Bearer` and the token.
    header: HeaderValue,
    until: Instant,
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

impl Tokens {
    pub fn new(http: Arc<Http>, login: String) -> Arc<Self> {
        Arc::new(Self {
            http,
            login,
            slots: std::sync::Mutex::default(),
        })
    }
}

/// One app and its secret.
pub(super) struct SignIn {
    tokens: Arc<Tokens>,
    slot: Arc<Slot>,
    tenant: String,
    client: String,
    secret: SecretString,
}

impl SignIn {
    pub fn new(tokens: Arc<Tokens>, tenant: &str, client: &str, secret: SecretString) -> Self {
        let hash = Sha256::digest(secret.expose_secret()).into();
        let key = (tenant.to_owned(), client.to_owned(), hash);
        let slot = Arc::clone(
            tokens
                .slots
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(key)
                .or_insert_with(|| {
                    Arc::new(Slot {
                        pacer: Pacer::new(Rates {
                            requests_per_second: f64::INFINITY,
                            burst: f64::INFINITY,
                            bytes_per_second: f64::INFINITY,
                            byte_burst: f64::INFINITY,
                            open: 1,
                        }),
                        token: Mutex::default(),
                    })
                }),
        );
        Self {
            tokens,
            slot,
            tenant: tenant.to_owned(),
            client: client.to_owned(),
            secret,
        }
    }

    /// The value of `Authorization`. `refused` is the one that got a 401: it is not given again.
    pub async fn token(&self, refused: Option<&HeaderValue>) -> Result<HeaderValue, MailError> {
        let mut kept = self.slot.token.lock().await;
        if let Some(token) = &*kept
            && token.until > Instant::now()
            && Some(&token.header) != refused
        {
            return Ok(token.header.clone());
        }
        let token = kept.insert(self.request().await?);
        Ok(token.header.clone())
    }

    async fn request(&self) -> Result<Token, MailError> {
        let (login, tenant) = (&self.tokens.login, encode(&self.tenant));
        let url = Url::parse(&format!("{login}/{tenant}/oauth2/v2.0/token"));
        let mut request = Request::new(Method::POST, url.map_err(|_| config())?);
        let form = HeaderValue::from_static("application/x-www-form-urlencoded");
        request.headers_mut().insert(CONTENT_TYPE, form);
        let body = format!(
            "client_id={}&scope=https%3A%2F%2Fgraph.microsoft.com%2F.default&client_secret={}&grant_type=client_credentials",
            encode(&self.client),
            encode(self.secret.expose_secret())
        );
        *request.body_mut() = Some(body.into());

        let unavailable = || mail_error(ErrorClass::Unavailable, "graph:token:unavailable");
        let Ok(reply) = self.tokens.http.send(&self.slot.pacer, request).await else {
            let error = unavailable();
            tracing::debug!(method = %Method::POST, code = %error.code, "no answer");
            return Err(error);
        };
        let error = match reply.status {
            200 => {
                let granted = serde_json::from_slice(&reply.body).ok();
                return granted.as_ref().and_then(token).ok_or_else(unavailable);
            }
            // "Try later" is no refusal.
            408 | 429 => unavailable(),
            // A body that broke off is empty too. It does not say that the secret is wrong.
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
                        "invalid_request",
                        "invalid_grant",
                        "invalid_scope",
                    ];
                    let known = known.into_iter().find(|known| *known == error);
                    let code = format!("graph:token:{}", known.unwrap_or("refused"));
                    mail_error(ErrorClass::Fatal, &code)
                }
            }
            _ => unavailable(),
        };
        tracing::debug!(method = %Method::POST, status = reply.status, code = %error.code, "no token");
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
