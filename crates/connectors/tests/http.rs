//! The HTTP client against a small server that counts.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use emaigrator_connectors::{
    BaseUrls, Pacer, Rates,
    http::{Http, NoAnswer, retry_after},
};
use emaigrator_core::LimitSettings;
use futures_util::{future::join_all, stream};
use reqwest::{Request, Url};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket},
};

#[derive(Default)]
struct Seen {
    open: AtomicUsize,
    most_open: AtomicUsize,
    /// Method and path, headers, body, and the time of arrival.
    requests: Mutex<Vec<(String, HeaderMap, Bytes, Instant)>>,
}

impl Seen {
    fn paths(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests.iter().map(|(path, ..)| path.clone()).collect()
    }
}

/// `/status/503` answers with that status, `/slow` after 50 ms, `/never` not at all. `/late` sends its body 50 ms
/// after the head, and is open until then. `/steady` sends ten pieces 100 ms apart, and `/silent` one
/// and then nothing more.
async fn answer(
    State(seen): State<Arc<Seen>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request = (format!("{method} {uri}"), headers, body, Instant::now());
    seen.requests.lock().unwrap().push(request);
    let open = seen.open.fetch_add(1, SeqCst) + 1;
    seen.most_open.fetch_max(open, SeqCst);
    if uri.path() == "/late" {
        let body = async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            seen.open.fetch_sub(1, SeqCst);
            Ok::<_, Infallible>("hello")
        };
        return Body::from_stream(stream::once(body)).into_response();
    }
    if matches!(uri.path(), "/steady" | "/silent") {
        let wait = if uri.path() == "/steady" { 100 } else { 60_000 };
        let pieces = stream::unfold(0, move |sent| async move {
            if sent > 0 {
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
            (sent < 10).then_some((Ok::<_, Infallible>("x"), sent + 1))
        });
        return Body::from_stream(pieces).into_response();
    }
    let wait = match uri.path() {
        "/slow" => 50,
        "/never" => 60_000,
        _ => 0,
    };
    tokio::time::sleep(Duration::from_millis(wait)).await;
    seen.open.fetch_sub(1, SeqCst);
    let Some(status) = uri.path().strip_prefix("/status/") else {
        return "hello".into_response();
    };
    let status: StatusCode = status.parse().unwrap();
    let headers = match (status.as_u16(), uri.query()) {
        (302, _) => vec![("location", "/target".to_owned())],
        (_, Some(wait)) => vec![("retry-after", wait.to_owned())],
        _ => vec![],
    };
    (status, axum::response::AppendHeaders(headers), "no").into_response()
}

/// The address of a running server and what it has seen.
async fn server() -> (String, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let app = Router::new().fallback(answer).with_state(Arc::clone(&seen));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (base, seen)
}

fn client(graph: &str, timeout: Duration) -> Arc<Http> {
    let urls = BaseUrls {
        graph: graph.to_owned(),
        ..BaseUrls::default()
    };
    Http::new(&urls, timeout).unwrap()
}

fn graph_pacer() -> Arc<Pacer> {
    Pacer::new(Rates::graph(&LimitSettings::default()))
}

fn request(method: Method, url: &str) -> Request {
    Request::new(method, url.parse::<Url>().unwrap())
}

const SHORT: Duration = Duration::from_secs(10);

#[tokio::test(flavor = "multi_thread")]
async fn g38_every_request_takes_a_permit_and_never_more_than_four_are_open() {
    let (base, seen) = server().await;
    let (http, pacer) = (client(&base, SHORT), graph_pacer());
    let calls: Vec<_> = (0..20)
        .map(|_| {
            let (http, pacer) = (Arc::clone(&http), Arc::clone(&pacer));
            let request = request(Method::GET, &format!("{base}/slow"));
            tokio::spawn(async move { http.send(&pacer, request).await.unwrap().status })
        })
        .collect();
    for call in calls {
        assert_eq!(call.await.unwrap(), 200);
    }
    assert_eq!(seen.requests.lock().unwrap().len(), 20);
    assert_eq!(seen.most_open.load(SeqCst), 4);

    // 429, 509 and a 503 that names a wait hold back the next request, a read too.
    for status in [429, 503, 509] {
        let pacer = graph_pacer();
        let url = format!("{base}/status/{status}?1");
        let reply = http
            .send(&pacer, request(Method::POST, &url))
            .await
            .unwrap();
        assert_eq!(reply.status, status);
        assert_eq!(reply.retry_after, Some(Duration::from_secs(1)));
        let answered = Instant::now();
        let get = request(Method::GET, &format!("{base}/"));
        assert_eq!(http.send(&pacer, get).await.unwrap().status, 200);
        let arrived = seen.requests.lock().unwrap().last().unwrap().3;
        // `answered` is a moment after the pacer began to count.
        assert!(arrived - answered >= Duration::from_millis(950), "{status}");
    }
    for (path, blocked) in [
        ("/status/429", true),
        ("/status/509", true),
        ("/status/503", false),
        ("/status/500?1", false),
        ("/", false),
    ] {
        let pacer = graph_pacer();
        let get = request(Method::GET, &format!("{base}{path}"));
        http.send(&pacer, get).await.unwrap();
        assert_eq!(pacer.blocked_until().is_some(), blocked, "{path}");
    }
}

/// The limit of the client is for the whole answer. A request with a longer one of its own may take
/// that long, but the limit of the client stays the longest time without a byte.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_answer_may_take_longer_than_a_silent_one() {
    let (base, _) = server().await;
    let http = client(&base, Duration::from_millis(500));
    for (path, own, expected) in [
        ("/steady", Some(SHORT), Ok("xxxxxxxxxx")),
        ("/silent", Some(SHORT), Err(NoAnswer::Timeout)),
        ("/steady", None, Err(NoAnswer::Timeout)),
        ("/silent", None, Err(NoAnswer::Timeout)),
        (
            "/steady",
            Some(Duration::from_millis(300)),
            Err(NoAnswer::Timeout),
        ),
    ] {
        let mut get = request(Method::GET, &format!("{base}{path}"));
        *get.timeout_mut() = own;
        let start = Instant::now();
        let reply = http.send(&graph_pacer(), get).await;
        let body = reply.map(|reply| reply.body);
        assert_eq!(body, expected.map(Bytes::from), "{path} {own:?}");
        assert!(start.elapsed() < Duration::from_secs(5), "{path} {own:?}");
    }
}

/// Reads and upload parts together, answers whose body comes later, and another limit.
#[tokio::test(flavor = "multi_thread")]
async fn upload_parts_and_late_bodies_count_as_open_requests() {
    for (path, limit) in [("/slow", 4), ("/late", 4), ("/slow", 2)] {
        let (base, seen) = server().await;
        let http = client(&base, SHORT);
        let pacer = Pacer::new(Rates::graph(&LimitSettings {
            graph_open_requests: limit,
            ..LimitSettings::default()
        }));
        let url = format!("{base}{path}");
        let to = http.upload_url(&url).unwrap();
        let pairs = (0..10).map(|_| async {
            let part = http.put_part(&pacer, &to, "bytes 0-2/10", Bytes::from_static(b"abc"));
            let read = http.send(&pacer, request(Method::GET, &url));
            let (part, read) = tokio::join!(part, read);
            assert_eq!(
                (&part.unwrap().body[..], &read.unwrap().body[..]),
                (&b"hello"[..], &b"hello"[..])
            );
        });
        join_all(pairs).await;
        assert_eq!(seen.most_open.load(SeqCst), limit as usize, "{path}");
    }
}

/// The body counts too: the second request waits for the bytes of the first.
#[tokio::test]
async fn a_request_pays_for_its_body() {
    let (base, _) = server().await;
    let http = client(&base, SHORT);
    let pacer = Pacer::new(Rates {
        bytes_per_second: 1000.0,
        byte_burst: 1000.0,
        ..Rates::imap(&LimitSettings::default())
    });
    let start = Instant::now();
    for _ in 0..2 {
        let mut post = request(Method::POST, &format!("{base}/"));
        *post.body_mut() = Some(vec![b'x'; 1000].into());
        assert_eq!(http.send(&pacer, post).await.unwrap().status, 200);
    }
    assert!(start.elapsed() >= Duration::from_millis(950));
    let post = request(Method::POST, &format!("{base}/"));
    let parts = vec![Bytes::from(vec![b'x'; 500]); 2];
    http.upload(&pacer, 1, post, parts).await.unwrap();
    assert!(start.elapsed() >= Duration::from_millis(1950));
}

#[tokio::test]
async fn graph_new_3_an_import_is_sent_once() {
    let (base, seen) = server().await;
    let http = client(&base, SHORT);
    for status in [503, 504] {
        let post = request(Method::POST, &format!("{base}/status/{status}"));
        let reply = http.send(&graph_pacer(), post).await.unwrap();
        assert_eq!((reply.status, &reply.body[..]), (status, &b"no"[..]));
    }
    assert_eq!(seen.paths(), ["POST /status/503", "POST /status/504"]);

    // A server that answers a GET, and reads a POST and hangs up.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let posts = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&posts);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut text = [0; 4096];
            while socket.read(&mut text).await.unwrap() > 0 {
                if text.starts_with(b"POST") {
                    count.fetch_add(1, SeqCst);
                    break;
                }
                let ok = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
                socket.write_all(ok).await.unwrap();
            }
        }
    });
    // Once on a connection that was used before, once on a new one.
    let http = client(&base, SHORT);
    let get = request(Method::GET, &format!("{base}/"));
    assert!(http.send(&graph_pacer(), get).await.is_ok());
    for sent in [1, 2] {
        let post = request(Method::POST, &format!("{base}/"));
        let answer = http.send(&graph_pacer(), post).await;
        assert_eq!(answer.err(), Some(NoAnswer::Lost));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(posts.load(SeqCst), sent);
    }
}

#[tokio::test]
async fn redirects_and_other_hosts_are_refused() {
    let (base, seen) = server().await;
    let (other, other_seen) = server().await;
    let http = client(&base, SHORT);
    let get = request(Method::GET, &format!("{base}/status/302"));
    let reply = http.send(&graph_pacer(), get).await.unwrap();
    assert_eq!(reply.status, 302);
    assert_eq!(reply.headers["location"], "/target");
    assert_eq!(seen.paths(), ["GET /status/302"]);

    for url in [
        format!("{other}/"),
        base.replace("http:", "https:"),
        "https://graph.microsoft.com/".to_owned(),
        "https://login.microsoftonline.com.example.com/".to_owned(),
        "http://login.microsoftonline.com/".to_owned(),
        "data:text/plain,x".to_owned(),
    ] {
        let answer = http.send(&graph_pacer(), request(Method::GET, &url)).await;
        assert_eq!(answer.err(), Some(NoAnswer::HostRefused), "{url}");
    }
    assert_eq!(other_seen.paths(), Vec::<String>::new());
}

#[tokio::test]
async fn no_answer_says_what_happened() {
    let (base, _) = server().await;
    let never = request(Method::GET, &format!("{base}/never"));
    let http = client(&base, Duration::from_millis(100));
    let answer = http.send(&graph_pacer(), never).await;
    assert_eq!(answer.err(), Some(NoAnswer::Timeout));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let get = request(Method::GET, &closed);
    let answer = client(&closed, SHORT).send(&graph_pacer(), get).await;
    assert_eq!(answer.err(), Some(NoAnswer::Connect));
}

/// A throttle costs a message none of its tries, so it must not look like a lost connection. The
/// other refusals say enough without their body too.
#[tokio::test]
async fn a_refusal_with_a_cut_body_keeps_its_status() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    // Answers with the status line and headers in the path, promises 10 bytes and sends 2. After a
    // status of 418 or 206 it never ends.
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut text = [0; 4096];
            let length = socket.read(&mut text).await.unwrap();
            let text = String::from_utf8_lossy(&text[..length]).into_owned();
            let path = text.split(' ').nth(1).unwrap();
            let (status, wait) = path[1..].split_once('/').unwrap();
            let wait = if wait.is_empty() {
                String::new()
            } else {
                format!("retry-after: {wait}\r\n")
            };
            let answer = format!("HTTP/1.1 {status} X\r\n{wait}content-length: 10\r\n\r\nno");
            socket.write_all(answer.as_bytes()).await.unwrap();
            if ["418", "206"].contains(&status) {
                open.push(socket);
            }
        }
    });
    let http = client(&base, SHORT);
    for (path, status, throttled) in [
        ("429/", 429, true),
        ("429/7", 429, true),
        ("509/", 509, true),
        ("503/7", 503, true),
        ("503/", 503, false),
        ("500/7", 500, false),
        ("404/", 404, false),
        ("302/", 302, false),
    ] {
        let pacer = graph_pacer();
        let get = request(Method::GET, &format!("{base}/{path}"));
        let reply = http
            .send(&pacer, get)
            .await
            .unwrap_or_else(|e| panic!("{path}: {e:?}"));
        let wait = path.ends_with('7').then_some(Duration::from_secs(7));
        assert_eq!((reply.status, reply.retry_after), (status, wait), "{path}");
        assert_eq!(reply.body, Bytes::new(), "{path}");
        assert_eq!(pacer.blocked_until().is_some(), throttled, "{path}");
    }
    for path in ["200/", "201/7"] {
        let get = request(Method::GET, &format!("{base}/{path}"));
        let answer = http.send(&graph_pacer(), get).await;
        assert_eq!(answer.err(), Some(NoAnswer::Lost), "{path}");
    }
    // Enough for the status to arrive on a busy computer. Both wait at the same time.
    let http = client(&base, Duration::from_secs(3));
    let endless = async |path: &str| {
        let get = request(Method::GET, &format!("{base}/{path}"));
        http.send(&graph_pacer(), get).await
    };
    let (refused, granted) = tokio::join!(endless("418/"), endless("206/"));
    let refused = refused.unwrap();
    assert_eq!((refused.status, refused.body), (418, Bytes::new()));
    assert_eq!(granted.err(), Some(NoAnswer::Timeout));
}

/// Reads a request in pieces of 256 KB, one each 50 ms, and notes how much came. Stops after `most` bytes. Answers
/// when it has the whole body, unless it is to be silent.
async fn slow_reader(most: usize, is_silent: bool) -> (String, Arc<AtomicUsize>) {
    let socket = TcpSocket::new_v4().unwrap();
    // Linux would take many megabytes in advance.
    socket.set_recv_buffer_size(256 * 1024).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(1).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let read = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&read);
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut piece = vec![0; 256 * 1024];
        while count.load(SeqCst) < most {
            tokio::time::sleep(Duration::from_millis(50)).await;
            count.fetch_add(socket.read(&mut piece).await.unwrap(), SeqCst);
        }
        if !is_silent {
            let ok = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
            socket.write_all(ok).await.unwrap();
        }
        // Longer than the test. A closed connection would be another end.
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    (base, read)
}

/// Nothing comes back during an upload. It may take longer than the limit as long as the server reads, and ends
/// when the server stops or never answers.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_on_a_slow_line_ends_only_when_it_stands_still() {
    // The system of the sender takes up to 4 MB in advance, and the server needs about a second for them.
    const LIMIT: Duration = Duration::from_secs(3);
    let body = 24 * 1024 * 1024;
    let upload = async |most: usize, is_silent, expected| {
        let (base, read) = slow_reader(most, is_silent).await;
        let http = client(&base, LIMIT);
        let mut post = request(Method::POST, &format!("{base}/"));
        // For a small request. It does not count here.
        *post.timeout_mut() = Some(LIMIT);
        let parts = vec![Bytes::from(vec![b'x'; body - 2]), Bytes::from_static(b"yz")];
        let start = Instant::now();
        let reply = http.upload(&graph_pacer(), 1, post, parts).await;
        assert_eq!(reply.map(|reply| reply.status), expected, "{most}");
        // Longer than the limit, and not without an end.
        let took = start.elapsed();
        assert!(took > LIMIT && took < Duration::from_secs(30), "{took:?}");
        assert!(read.load(SeqCst) >= most);
    };
    tokio::join!(
        upload(body, false, Ok(200)),
        upload(body, true, Err(NoAnswer::Timeout)),
        upload(1024 * 1024, true, Err(NoAnswer::Timeout)),
    );
}

#[tokio::test]
async fn an_upload_sends_its_parts_as_one_body_and_only_to_a_known_host() {
    let (base, seen) = server().await;
    let http = client(&base, SHORT);
    let parts = || {
        vec![
            Bytes::from_static(b"one "),
            Bytes::new(),
            Bytes::from(vec![b'2'; 200_000]),
        ]
    };
    let post = request(Method::POST, &format!("{base}/status/429?7"));
    let pacer = graph_pacer();
    let reply = http.upload(&pacer, 1, post, parts()).await.unwrap();
    assert_eq!(
        (reply.status, reply.retry_after),
        (429, Some(Duration::from_secs(7)))
    );
    assert!(pacer.blocked_until().is_some());
    {
        let requests = seen.requests.lock().unwrap();
        let (_, headers, body, _) = &requests[0];
        assert_eq!(headers["content-length"], "200004");
        assert_eq!(*body, parts().concat());
    }
    let elsewhere = request(Method::POST, "https://upload.example.com/");
    let refused = http.upload(&graph_pacer(), 1, elsewhere, parts()).await;
    assert_eq!(refused.err(), Some(NoAnswer::HostRefused));
}

#[tokio::test]
async fn an_upload_part_carries_no_sign_in() {
    let (base, seen) = server().await;
    let http = client(&base, SHORT);
    let to = http.upload_url(&format!("{base}/up?token=s3cret")).unwrap();
    assert!(!format!("{to:?}").contains("s3cret"));
    let part = Bytes::from_static(b"abc");
    let reply = http
        .put_part(&graph_pacer(), &to, "bytes 0-2/10", part)
        .await
        .unwrap();
    assert_eq!(reply.status, 200);
    {
        let requests = seen.requests.lock().unwrap();
        let (path, headers, body, _) = &requests[0];
        assert_eq!(path, "PUT /up?token=s3cret");
        assert_eq!(headers["content-range"], "bytes 0-2/10");
        assert_eq!(headers["content-length"], "3");
        assert!(!headers.contains_key("authorization"));
        assert_eq!(&body[..], b"abc");
    }

    assert!(
        http.upload_url("https://outlook.office.com/up?a=b")
            .is_some()
    );
    let (other, _) = server().await;
    for refused in [
        format!("{other}/up"),
        "http://outlook.office.com/up".to_owned(),
        "ftp://outlook.office.com/up".to_owned(),
        "/up".to_owned(),
        String::new(),
        // The library would turn these into an `Authorization` header.
        "https://user:pass@outlook.office.com/up".to_owned(),
        "https://user@outlook.office.com/up".to_owned(),
    ] {
        assert!(http.upload_url(&refused).is_none(), "{refused}");
    }
}

#[test]
fn a_wrong_base_address_stops_the_start() {
    for graph in ["", "graph.microsoft.com", "data:text/plain,x"] {
        let urls = BaseUrls {
            graph: graph.to_owned(),
            ..BaseUrls::default()
        };
        assert!(Http::new(&urls, SHORT).is_err(), "{graph}");
    }
}

#[test]
fn retry_after_reads_seconds_and_dates() {
    // 24 December 2026, 12:00:00.
    let noon = SystemTime::UNIX_EPOCH + Duration::from_hours(499_476);
    let date = "Thu, 24 Dec 2026 12:00:30 GMT";
    let digits = "9".repeat(30);
    for (text, now, seconds) in [
        ("30", noon, Some(30)),
        (" 30 ", noon, Some(30)),
        ("0", noon, Some(0)),
        (date, noon, Some(30)),
        (date, noon + Duration::from_mins(1), Some(0)),
        ("86400", noon, Some(3600)),
        ("9999999999999999999", noon, Some(3600)),
        (&digits, noon, Some(3600)),
        ("Tue, 01 Jan 2030 00:00:00 GMT", noon, Some(3600)),
        ("-5", noon, None),
        ("+5", noon, None),
        ("not-a-number", noon, None),
        ("", noon, None),
        (" ", noon, None),
    ] {
        assert_eq!(
            retry_after(text, now),
            seconds.map(Duration::from_secs),
            "{text}"
        );
    }
}
