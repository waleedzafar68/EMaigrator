//! Who sends a request: the session cookie, and the address behind a proxy.

use std::net::{IpAddr, SocketAddr};

use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, request::Parts},
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use emaigrator_core::Settings;
use emaigrator_engine::{SessionToken, User};
use ipnet::IpNet;
use secrecy::ExposeSecret;
use time::Duration;

use crate::{
    AppState,
    error::{ApiError, Code},
};

/// The hard end of a session.
const LONGEST: Duration = Duration::hours(12);

/// The first argument of every handler that needs a session.
pub struct SignedIn {
    pub user: User,
    pub token: SessionToken,
}

/// `SignedIn` leaves it in the request for whoever reads the body.
#[derive(Clone)]
pub(crate) struct Session {
    app: AppState,
    token: SessionToken,
}

impl Session {
    /// Asks once more, when the whole body is there. `None`: a route without a session.
    pub(crate) async fn is_open(session: Option<Self>) -> Result<(), ApiError> {
        if let Some(Self { app, token }) = session {
            let user = app.store.session(&token).await?;
            user.ok_or_else(|| ApiError::new(Code::Unauthenticated))?;
        }
        Ok(())
    }
}

/// In place of `SignedIn`, for what only an admin may do.
pub struct Admin(pub User);

fn https(settings: &Settings) -> bool {
    settings.public_url.starts_with("https://")
}

/// With `__Host-` no other host of the domain can set it, but browsers take that name only on https.
fn name(settings: &Settings) -> &'static str {
    if https(settings) {
        "__Host-emaigrator"
    } else {
        "emaigrator"
    }
}

fn cookie(settings: &Settings, value: String, max_age: Duration) -> CookieJar {
    let cookie = Cookie::build((name(settings), value))
        .path("/")
        .http_only(true)
        .secure(https(settings))
        .same_site(SameSite::Strict)
        .max_age(max_age);
    CookieJar::new().add(cookie)
}

/// For the answer of a sign-in.
pub(crate) fn open(settings: &Settings, token: &SessionToken) -> CookieJar {
    cookie(settings, token.0.expose_secret().to_owned(), LONGEST)
}

/// For the answer of a sign-out: the browser forgets the cookie.
pub(crate) fn close(settings: &Settings) -> CookieJar {
    cookie(settings, String::new(), Duration::ZERO)
}

/// What the request sent. Only `Store::session` knows whether it is a session.
pub(crate) fn token(settings: &Settings, headers: &HeaderMap) -> Option<SessionToken> {
    let jar = CookieJar::from_headers(headers);
    let value = jar.get(name(settings))?.value();
    Some(SessionToken(value.into()))
}

impl FromRequestParts<AppState> for SignedIn {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        let nobody = || ApiError::new(Code::Unauthenticated);
        let token = token(&app.settings, &parts.headers).ok_or_else(nobody)?;
        let user = app.store.session(&token).await?.ok_or_else(nobody)?;
        parts.extensions.insert(Session {
            app: app.clone(),
            token: token.clone(),
        });
        Ok(Self { user, token })
    }
}

impl FromRequestParts<AppState> for Admin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        let SignedIn { user, .. } = SignedIn::from_request_parts(parts, app).await?;
        if user.is_admin {
            Ok(Self(user))
        } else {
            Err(ApiError::new(Code::Forbidden))
        }
    }
}

/// The setting `trusted_proxies`. The error names the entry, not its value.
pub fn trusted_proxies(settings: &Settings) -> Result<Vec<IpNet>, String> {
    let entries = settings.trusted_proxies.iter().enumerate();
    let parsed = entries.map(|(at, entry)| {
        entry.parse().map_err(|_| {
            format!("trusted_proxies[{at}]: must be a network such as 10.0.0.0/8 or 10.0.0.1/32")
        })
    });
    parsed.collect()
}

/// The address that the limits count for. Walks `X-Forwarded-For` from the right, because each proxy adds the address
/// of its own caller there, and stops at the first address that is no trusted proxy: everything to the left of it can
/// be made up.
pub fn client_address(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let mut address = peer.to_canonical();
    let lines = headers.get_all("x-forwarded-for").iter().rev();
    // A line that is no text becomes one entry that is no address.
    let mut entries = lines.flat_map(|line| line.to_str().unwrap_or_default().rsplit(','));
    while trusted.iter().any(|network| network.contains(&address)) {
        let Some(next) = entries.next().and_then(entry) else {
            break;
        };
        address = next.to_canonical();
    }
    address
}

/// Some proxies add the port, and brackets around IPv6.
fn entry(text: &str) -> Option<IpAddr> {
    let text = text.trim();
    let with_port = || text.parse().map(|address: SocketAddr| address.ip()).ok();
    let in_brackets = || text.strip_prefix('[')?.strip_suffix(']')?.parse().ok();
    text.parse().ok().or_else(with_port).or_else(in_brackets)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn walk(peer: &str, lines: &[&[u8]]) -> String {
        let trusted = ["10.0.0.0/8", "fd00::/8"].map(|network| network.parse().unwrap());
        let mut headers = HeaderMap::new();
        for line in lines {
            let line = HeaderValue::from_bytes(line).unwrap();
            headers.append("x-forwarded-for", line);
        }
        client_address(peer.parse().unwrap(), &headers, &trusted).to_string()
    }

    #[test]
    fn client_address_walks_from_the_right() {
        for (peer, header, expected) in [
            ("10.0.0.2", "198.51.100.1, 203.0.113.7", "203.0.113.7"),
            ("10.0.0.2", "203.0.113.7, 10.0.0.9", "203.0.113.7"),
            ("203.0.113.50", "198.51.100.1", "203.0.113.50"),
            ("203.0.113.50", "10.0.0.9", "203.0.113.50"),
            ("::ffff:10.0.0.2", "203.0.113.7", "203.0.113.7"),
            ("10.0.0.2", "junk, 10.0.0.9", "10.0.0.9"),
            // Only proxies.
            ("10.0.0.2", "10.0.0.8,10.0.0.9", "10.0.0.8"),
            ("10.0.0.2", "::ffff:203.0.113.7", "203.0.113.7"),
            ("10.0.0.2", "203.0.113.7,::ffff:10.0.0.9", "203.0.113.7"),
            // With a port, and with brackets.
            ("10.0.0.2", "203.0.113.7:4711", "203.0.113.7"),
            ("10.0.0.2", "[2001:db8::1]:4711", "2001:db8::1"),
            ("10.0.0.2", "203.0.113.7, [fd00::1]", "203.0.113.7"),
            // What is no address ends the walk, so nothing to the left of it is believed.
            ("10.0.0.2", "", "10.0.0.2"),
            ("10.0.0.2", "203.0.113.7,", "10.0.0.2"),
            ("10.0.0.2", "203.0.113.7,,10.0.0.9", "10.0.0.9"),
            ("10.0.0.2", "203.0.113.7, unknown", "10.0.0.2"),
            ("10.0.0.2", "203.0.113.7 10.0.0.9", "10.0.0.2"),
        ] {
            assert_eq!(walk(peer, &[header.as_bytes()]), expected, "{header}");
        }
    }

    #[test]
    fn all_lines_of_the_header_are_one_list() {
        let own: &[u8] = b"203.0.113.7";
        assert_eq!(walk("10.0.0.2", &[]), "10.0.0.2");
        assert_eq!(walk("10.0.0.2", &[b"198.51.100.1", own]), "203.0.113.7");
        assert_eq!(walk("10.0.0.2", &[own, b"10.0.0.9"]), "203.0.113.7");
        assert_eq!(walk("10.0.0.2", &[own, b"\xff"]), "10.0.0.2");
    }
}
