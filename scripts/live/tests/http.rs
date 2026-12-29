use live::{graph, http::{retry_after, send}};
use std::time::{Duration, Instant, SystemTime};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::*};

#[test]
fn retry_after_both_forms() {
    let now = httpdate::parse_http_date("Thu, 24 Dec 2026 10:00:00 GMT").unwrap();
    assert_eq!(retry_after(" 7 ", now), Some(Duration::from_secs(7)));
    assert_eq!(retry_after("Thu, 24 Dec 2026 10:00:30 GMT", now), Some(Duration::from_secs(30)));
    assert_eq!(retry_after("Thu, 24 Dec 2026 09:00:00 GMT", now), Some(Duration::ZERO));
    assert_eq!(retry_after("soon", now), None);
}

#[tokio::test]
async fn waits_as_told_and_does_not_replay_unsafe_posts() {
    let s = MockServer::start().await;
    let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(2));
    Mock::given(path("/a")).respond_with(ResponseTemplate::new(429).insert_header("Retry-After", date)).up_to_n_times(1).mount(&s).await;
    Mock::given(path("/a")).respond_with(ResponseTemplate::new(200)).mount(&s).await;
    Mock::given(path("/b")).respond_with(ResponseTemplate::new(503)).expect(1).mount(&s).await;
    let c = reqwest::Client::new();
    let t = Instant::now();
    assert_eq!(send(c.post(s.uri() + "/a").body("x"), false, 3, Duration::from_secs(9)).await.unwrap().status(), 200);
    assert!(t.elapsed() >= Duration::from_millis(900), "the date form was obeyed: {:?}", t.elapsed());
    assert_eq!(send(c.post(s.uri() + "/b").body("x"), false, 3, Duration::from_secs(9)).await.unwrap().status(), 503);
}

/// The server reads the POST and closes without an answer: the message may have landed.
#[tokio::test]
async fn a_lost_answer_is_not_replayed() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering::SeqCst}};
    use tokio::{io::AsyncReadExt, net::TcpListener};
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/a", l.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let (mut got, mut buf) = (Vec::new(), [0; 1024]);
            while !got.ends_with(b"the body") {
                let n = s.read(&mut buf).await.unwrap();
                if n == 0 { break; }
                got.extend_from_slice(&buf[..n]);
            }
            count.fetch_add(1, SeqCst);
        }
    });
    let post = reqwest::Client::new().post(url).body("the body");
    assert!(send(post, false, 3, Duration::from_secs(9)).await.is_err());
    assert_eq!(seen.load(SeqCst), 1);
}

#[tokio::test]
async fn graph_token_import_and_upload_session() {
    let s = MockServer::start().await;
    let c = reqwest::Client::new();
    Mock::given(method("POST")).and(path("/t1/oauth2/v2.0/token")).and(body_string_contains("grant_type=client_credentials"))
        .and(body_string_contains("scope=https%3A%2F%2Fgraph.microsoft.com%2F.default"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"access_token": "tok", "expires_in": 3599, "token_type": "Bearer"}))).mount(&s).await;
    let tok = graph::token(&c, &s.uri(), "t1", "id", "s&cret").await.unwrap();
    assert_eq!((tok.access_token.as_str(), tok.expires_in), ("tok", 3599));

    Mock::given(method("POST")).and(path("/users/u@example.test/messages")).and(header("authorization", "Bearer tok"))
        .and(header("content-type", "text/plain")).and(body_string("U3ViamVjdDogeA0KDQpoaQ=="))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({"id": "M1"}))).expect(1).mount(&s).await;
    assert_eq!(graph::import_mime(&c, &s.uri(), "tok", "u@example.test", b"Subject: x\r\n\r\nhi").await.unwrap().id, "M1");

    let data = vec![7u8; graph::CHUNK + 1000];
    Mock::given(method("POST")).and(path("/users/u@example.test/messages/M1/attachments/createUploadSession"))
        .and(body_json(serde_json::json!({"AttachmentItem": {"attachmentType": "file", "name": "f", "size": data.len()}})))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({"uploadUrl": s.uri() + "/up?authtoken=x"}))).mount(&s).await;
    let (n, last) = (data.len(), graph::CHUNK);
    Mock::given(method("PUT")).and(path("/up")).and(header("content-range", format!("bytes 0-{}/{n}", last - 1).as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"nextExpectedRanges": [last.to_string()]}))).expect(1).mount(&s).await;
    Mock::given(method("PUT")).and(path("/up")).and(header("content-range", format!("bytes {last}-{}/{n}", n - 1).as_str()))
        .respond_with(ResponseTemplate::new(201).insert_header("Location", "https://o/Attachments('A1')")).expect(1).mount(&s).await;
    assert_eq!(graph::upload(&c, &s.uri(), "tok", "u@example.test", "M1", "f", &data).await.unwrap(), "https://o/Attachments('A1')");
    for r in s.received_requests().await.unwrap().iter().filter(|r| r.method.as_str() == "PUT") {
        assert!(!r.headers.contains_key("authorization"), "the token must not go to the upload host");
    }
}
