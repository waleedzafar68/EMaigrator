use crate::http::send;
use base64::{Engine, prelude::BASE64_STANDARD};
use reqwest::{Client, StatusCode, header::{CONTENT_RANGE, CONTENT_TYPE, LOCATION}};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

const CAP: Duration = Duration::from_secs(300);
/// Below the documented 4 MB per PUT. A multiple of 327,680 is not required for Outlook items.
pub const CHUNK: usize = 3_932_160;

#[derive(Deserialize)]
pub struct Token { pub access_token: String, pub expires_in: u64 }
#[derive(Deserialize)]
pub struct Message { pub id: String }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session { upload_url: String }

pub async fn token(c: &Client, login: &str, tenant: &str, id: &str, secret: &str) -> reqwest::Result<Token> {
    let form = [("grant_type", "client_credentials"), ("client_id", id), ("client_secret", secret), ("scope", "https://graph.microsoft.com/.default")];
    send(c.post(format!("{login}/{tenant}/oauth2/v2.0/token")).form(&form), true, 4, CAP).await?.error_for_status()?.json().await
}

pub async fn import_mime(c: &Client, base: &str, tok: &str, user: &str, mime: &[u8]) -> reqwest::Result<Message> {
    let r = c.post(format!("{base}/users/{user}/messages")).bearer_auth(tok).header(CONTENT_TYPE, "text/plain").body(BASE64_STANDARD.encode(mime));
    send(r, false, 4, CAP).await?.error_for_status()?.json().await
}

/// Ok only when the last PUT answered 201 with a Location.
pub async fn upload(c: &Client, base: &str, tok: &str, user: &str, msg: &str, name: &str, data: &[u8]) -> Result<String, Box<dyn std::error::Error>> {
    let body = json!({"AttachmentItem": {"attachmentType": "file", "name": name, "size": data.len()}});
    let r = c.post(format!("{base}/users/{user}/messages/{msg}/attachments/createUploadSession")).bearer_auth(tok).json(&body);
    let s: Session = send(r, true, 4, CAP).await?.error_for_status()?.json().await?;
    let mut at = 0;
    for part in data.chunks(CHUNK) {
        // The URL carries its own token: no Authorization header here.
        let r = c.put(&s.upload_url).header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_RANGE, format!("bytes {}-{}/{}", at, at + part.len() - 1, data.len()))
            .body(part.to_vec());
        let resp = send(r, true, 4, CAP).await?.error_for_status()?;
        at += part.len();
        if at == data.len() {
            if resp.status() != StatusCode::CREATED { return Err(format!("last chunk answered {}", resp.status()).into()); }
            return Ok(resp.headers().get(LOCATION).ok_or("no Location")?.to_str()?.to_owned());
        }
    }
    Err("empty attachment".into())
}
