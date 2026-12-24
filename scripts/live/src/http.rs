use reqwest::{RequestBuilder, Response, StatusCode, header::RETRY_AFTER};
use std::time::{Duration, SystemTime};

/// Both forms of RFC 9110 section 10.2.3: seconds, or an HTTP date.
pub fn retry_after(v: &str, now: SystemTime) -> Option<Duration> {
    let v = v.trim();
    if let Ok(s) = v.parse::<u64>() { return Some(Duration::from_secs(s)); }
    Some(httpdate::parse_http_date(v).ok()?.duration_since(now).unwrap_or_default())
}

/// `replay_safe` = the same request twice does no harm. 429 is always safe: the server did not act.
/// Returns the last response, even when it is an error status. A wait above `cap` is handed back to the caller.
pub async fn send(req: RequestBuilder, replay_safe: bool, tries: u32, cap: Duration) -> reqwest::Result<Response> {
    let mut n = 0;
    loop {
        n += 1;
        let r = req.try_clone().expect("body must be bytes, not a stream").send().await;
        let (again, asked) = match &r {
            Ok(r) => {
                let s = r.status();
                (
                    s == StatusCode::TOO_MANY_REQUESTS || replay_safe && matches!(s.as_u16(), 408 | 500 | 502 | 503 | 504),
                    r.headers().get(RETRY_AFTER).and_then(|v| retry_after(v.to_str().ok()?, SystemTime::now())),
                )
            }
            Err(e) => (e.is_connect() || replay_safe && (e.is_timeout() || e.is_request()), None),
        };
        // shortcut: no jitter, add it before many workers share one mailbox
        let wait = asked.unwrap_or(Duration::from_millis(250 << n.min(7)));
        if !again || n >= tries || wait > cap {
            return r;
        }
        tokio::time::sleep(wait).await;
    }
}
