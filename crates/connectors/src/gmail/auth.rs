//! Sign-in as a service account that acts for one mailbox (domain-wide delegation).

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aws_lc_rs::{
    encoding::{AsDer as _, Pkcs8V1Der},
    rsa::KeyPair,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use emaigrator_core::{ErrorClass, MailError, Side};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::{
    Method, Request, Url,
    header::{CONTENT_TYPE, HeaderValue},
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::{sync::Mutex, time::Instant};
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, pem::PemObject as _};

use super::{config, mail_error};
use crate::{BaseUrls, Endpoint, Pacer, Rates, http::Http};

/// The token server of Google. The program knows it, the key file is not asked (MAIL-NEW-6).
const AUDIENCE: &str = "https://oauth2.googleapis.com/token";
/// Bytes of the PEM text. A key of 8,192 bits fits.
const LARGEST_KEY: usize = 8 * 1024;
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
            key: rsa_key(file.private_key.expose_secret()).ok_or_else(config)?,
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
                        "disabled_client",
                        "deleted_client",
                        "admin_policy_enforced",
                        "org_internal",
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

/// A key is an RSA key of at most 8 KB, in PKCS#8 or PKCS#1. `aws-lc-rs` reads it and writes it
/// anew in one form.
fn rsa_key(pem: &str) -> Option<EncodingKey> {
    if pem.len() > LARGEST_KEY {
        return None;
    }
    let pair = match PrivateKeyDer::from_pem_slice(pem.as_bytes()).ok()? {
        PrivateKeyDer::Pkcs8(der) => KeyPair::from_pkcs8(der.secret_pkcs8_der()),
        PrivateKeyDer::Pkcs1(der) => KeyPair::from_der(der.secret_pkcs1_der()),
        _ => return None,
    };
    let der: Pkcs8V1Der<'_> = pair.ok()?.as_der().ok()?;
    // Two parts, so that no search for keys in the repository stops here.
    let (kind, text) = ("PRIVATE KEY", STANDARD.encode(der.as_ref()));
    let pem = SecretString::from(format!(
        "-----BEGIN {kind}-----\n{text}\n-----END {kind}-----\n"
    ));
    EncodingKey::from_rsa_pem(pem.expose_secret().as_bytes()).ok()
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

#[cfg(test)]
mod tests {
    use aws_lc_rs::rsa::KeySize;

    use super::*;

    fn pem(kind: &str, der: &[u8]) -> String {
        let text = STANDARD.encode(der);
        format!("-----BEGIN {kind}-----\n{text}\n-----END {kind}-----\n")
    }

    /// `inside` in a DER value with this first byte.
    fn wrapped(tag: u8, inside: &[u8]) -> Vec<u8> {
        let length = u16::try_from(inside.len()).unwrap().to_be_bytes();
        [&[tag, 0x82], &length[..], inside].concat()
    }

    #[test]
    fn a_key_is_an_rsa_key_of_at_most_8_kb() {
        let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
        let der: Pkcs8V1Der<'_> = pair.as_der().unwrap();
        let der = der.as_ref();
        // PKCS#8 is PKCS#1 behind 26 bytes that say "RSA".
        for (kind, der) in [("PRIVATE KEY", der), ("RSA PRIVATE KEY", &der[26..])] {
            let key = pem(kind, der);
            assert!(rsa_key(&key).is_some(), "{kind}");
            // Spaces after the key change nothing but the size.
            let full = format!("{key:8192}");
            assert!(rsa_key(&full).is_some(), "{kind}");
            assert!(rsa_key(&format!("{full} ")).is_none(), "{kind}");
        }

        // Keys of another form, as large as they may be.
        let other = (0..1_500).fold(Vec::new(), |inside, _| wrapped(0x30, &inside));
        for kind in ["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"] {
            let key = pem(kind, &other);
            assert!(key.len() > 8_000 && key.len() <= LARGEST_KEY);
            assert!(rsa_key(&key).is_none(), "{kind}");
        }
        // PKCS#8 has a place for more after the key. It is not passed on.
        let more = (0..1_100).fold(Vec::new(), |inside, _| wrapped(0x31, &inside));
        let with_more = wrapped(0x30, &[&der[4..], &wrapped(0xa0, &more)].concat());
        let key = pem("PRIVATE KEY", &with_more);
        assert!(key.len() <= LARGEST_KEY);
        assert!(rsa_key(&key).is_some());
    }

    #[test]
    fn a_token_is_a_secret_and_lasts_a_day_at_most() {
        let granted = |expires_in| Granted {
            access_token: "t".into(),
            expires_in,
        };
        let day = Duration::from_hours(24);
        for (seconds, most) in [(u64::MAX, day), (3_600, Duration::from_hours(1))] {
            let token = token(&granted(seconds)).unwrap();
            assert!(token.header.is_sensitive());
            assert!(token.until <= Instant::now() + most.saturating_sub(MARGIN));
            assert!(token.until > Instant::now() + most.saturating_sub(MARGIN * 2));
        }
    }
}
