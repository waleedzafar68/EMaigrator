//! The fake Microsoft 365 must be as strict as the real one. Plain HTTP against it, as the
//! connector will speak.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use emaigrator_testkit::{FakeGraph, Fault, message};
use reqwest::{Method, RequestBuilder, Response};
use serde_json::{Value, json};

const USER: &str = "user@new.example.com";
const IMMUTABLE: (&str, &str) = ("Prefer", "IdType=\"ImmutableId\"");
const KEY: &str = "String {3b74794e-38b4-45dd-850a-9732dc65db17} Name MigrationKey";

struct Graph {
    fake: FakeGraph,
    http: reqwest::Client,
    base: String,
    token: String,
}

async fn start() -> Graph {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(USER);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let urls = fake.urls();
    assert_eq!(urls.graph, urls.graph_login);
    let base = urls.graph;
    let reply = token(&http, &base, FakeGraph::SECRET).await;
    assert_eq!(reply.status(), 200);
    let body: Value = reply.json().await.unwrap();
    let token = body["access_token"].as_str().unwrap().to_owned();
    Graph {
        fake,
        http,
        base,
        token,
    }
}

async fn token(http: &reqwest::Client, base: &str, secret: &str) -> Response {
    http.post(format!("{base}/{}/oauth2/v2.0/token", FakeGraph::TENANT))
        .form(&[
            ("client_id", FakeGraph::CLIENT),
            ("scope", "https://graph.microsoft.com/.default"),
            ("client_secret", secret),
            ("grant_type", "client_credentials"),
        ])
        .send()
        .await
        .unwrap()
}

impl Graph {
    /// `path` is what follows the mailbox, or a full address.
    fn call(&self, method: Method, path: &str) -> RequestBuilder {
        let url = if path.starts_with("http") {
            path.to_owned()
        } else {
            format!("{}/v1.0/users/{USER}{path}", self.base)
        };
        self.http.request(method, url).bearer_auth(&self.token)
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        read(self.call(Method::GET, path)).await
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        read(self.call(Method::POST, path).json(&body)).await
    }

    /// Imports as the connector does, with an immutable id.
    async fn import(&self, mime: &[u8]) -> (u16, Value) {
        read(
            self.call(Method::POST, "/messages")
                .header(IMMUTABLE.0, IMMUTABLE.1)
                .header("Content-Type", "text/plain")
                .body(STANDARD.encode(mime)),
        )
        .await
    }

    async fn draft(&self) -> String {
        let (status, body) = self.import(&message(Some("<d@x>"), "s", "m", &[])).await;
        assert_eq!(status, 201, "{body}");
        text(&body, "id")
    }

    /// Every item of a list, over all its pages.
    async fn all(&self, path: &str) -> Vec<Value> {
        let (mut path, mut items) = (path.to_owned(), Vec::new());
        loop {
            let (status, body) = self.get(&path).await;
            assert_eq!(status, 200, "{body}");
            items.extend(body["value"].as_array().unwrap().clone());
            match body["@odata.nextLink"].as_str() {
                Some(next) => next.clone_into(&mut path),
                None => return items,
            }
        }
    }
}

async fn read(request: RequestBuilder) -> (u16, Value) {
    let reply = request.send().await.unwrap();
    let status = reply.status().as_u16();
    let bytes = reply.bytes().await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

fn text(body: &Value, key: &str) -> String {
    body[key].as_str().unwrap().to_owned()
}

fn names(items: &[Value]) -> Vec<String> {
    items.iter().map(|i| text(i, "displayName")).collect()
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_default()
}

/// A filter as a client sends it: the whole value percent-encoded.
fn query(pairs: &[(&str, &str)]) -> String {
    let encode = |value: &str| {
        value
            .bytes()
            .map(|b| match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => char::from(b).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    let pairs: Vec<_> = pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .collect();
    format!("?{}", pairs.join("&"))
}

#[tokio::test]
async fn g98_a_one_level_listing_misses_nested_folders() {
    let graph = start().await;
    let q1 = graph.fake.add_folder(USER, &["Projects", "2024", "Q1"]);

    // A one-level lister: the top list and its next links, nothing more.
    let top = graph.all("/mailFolders?$top=100").await;
    let seen = names(&top);
    assert!(seen.contains(&"Projects".to_owned()), "{seen:?}");
    assert!(!seen.contains(&"2024".to_owned()) && !seen.contains(&"Q1".to_owned()));

    let projects = top.iter().find(|f| f["displayName"] == "Projects").unwrap();
    assert_eq!(projects["childFolderCount"], 1);
    // The root has a real id, and no list shows it.
    let root = text(projects, "parentFolderId");
    assert!(top.iter().all(|f| f["parentFolderId"] == root.as_str()));
    assert!(top.iter().all(|f| f["id"] != root.as_str()));

    let children = graph
        .all(&format!(
            "/mailFolders/{}/childFolders",
            text(projects, "id")
        ))
        .await;
    assert_eq!(names(&children), ["2024"]);
    let deeper = graph
        .all(&format!(
            "/mailFolders/{}/childFolders",
            text(&children[0], "id")
        ))
        .await;
    assert_eq!(deeper[0]["id"], q1.as_str());
    let paths = graph.fake.folders(USER);
    assert!(paths.contains(&vec!["Projects".into(), "2024".into(), "Q1".into()]));
    assert!(paths.contains(&vec!["Inbox".into()]));
}

#[tokio::test]
async fn pages_end_at_top_and_link_to_the_next_on_the_same_host() {
    let graph = start().await;
    let big = graph.fake.add_folder(USER, &["Big"]);
    for at in 0..150 {
        graph.fake.add_folder(USER, &["Big", &format!("f{at}")]);
    }
    let path = format!("/mailFolders/{big}/childFolders");

    let (_, first) = graph.get(&format!("{path}?$top=100")).await;
    assert_eq!(first["value"].as_array().unwrap().len(), 100);
    let next = text(&first, "@odata.nextLink");
    assert!(next.starts_with(&format!("{}/v1.0/", graph.base)), "{next}");
    let (_, second) = graph.get(&next).await;
    assert_eq!(second["value"].as_array().unwrap().len(), 50);
    assert_eq!(second.get("@odata.nextLink"), None);

    let (_, default) = graph.get(&path).await;
    assert_eq!(default["value"].as_array().unwrap().len(), 10);
    assert_eq!(graph.all(&path).await.len(), 150);
    // A count that is a multiple of `$top` ends without a link.
    let (_, whole) = graph.get(&format!("{path}?$top=150")).await;
    assert_eq!(whole.get("@odata.nextLink"), None);
    // The SDK writes `$` as `%24`.
    let (_, encoded) = graph.get(&format!("{path}?%24top=3")).await;
    assert_eq!(encoded["value"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn seven_fixed_names_answer_and_archive_only_once_added() {
    let graph = start().await;
    let inbox = graph.fake.add_folder(USER, &["Inbox"]);
    graph.fake.rename(USER, "inbox", "Posteingang");

    let (status, body) = graph
        .get("/mailFolders/inbox?$select=id,displayName,parentFolderId,childFolderCount")
        .await;
    assert_eq!((status, text(&body, "id")), (200, inbox));
    assert_eq!(body["displayName"], "Posteingang");
    for name in ["sentitems", "drafts", "deleteditems", "junkemail", "outbox"] {
        assert_eq!(graph.get(&format!("/mailFolders/{name}")).await.0, 200);
    }
    let (status, body) = graph.get("/mailFolders/archive").await;
    assert_eq!((status, code(&body)), (404, "ErrorItemNotFound"));
    let archive = graph.fake.add_folder(USER, &["Archive"]);
    let (_, body) = graph.get("/mailFolders/archive").await;
    assert_eq!(text(&body, "id"), archive);
    // learn.microsoft.com/graph/api/resources/mailfolder lists the root among the fixed names.
    let (status, root) = graph.get("/mailFolders/msgfolderroot").await;
    assert_eq!(status, 200, "{root}");
    let (_, inbox) = graph.get("/mailFolders/inbox").await;
    assert_eq!(root["id"], inbox["parentFolderId"]);
}

#[tokio::test]
async fn one_name_per_parent_in_any_letter_case() {
    let graph = start().await;
    let projects = graph.fake.add_folder(USER, &["Projects"]);

    let (status, body) = graph
        .post("/mailFolders", json!({"displayName": "projects"}))
        .await;
    assert_eq!((status, code(&body)), (409, "ErrorFolderExists"));

    // Under another parent the name is free.
    let child = format!("/mailFolders/{projects}/childFolders");
    let (status, body) = graph.post(&child, json!({"displayName": "Projects"})).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["parentFolderId"], projects.as_str());
    let (status, _) = graph.post(&child, json!({"displayName": "PROJECTS"})).await;
    assert_eq!(status, 409);

    // A hidden folder is listed only when asked for, and it still takes its name.
    let (status, _) = graph
        .post(
            "/mailFolders",
            json!({"displayName": "Secret", "isHidden": true}),
        )
        .await;
    assert_eq!(status, 201);
    assert!(!names(&graph.all("/mailFolders").await).contains(&"Secret".to_owned()));
    let hidden = graph.all("/mailFolders?includeHiddenFolders=true").await;
    assert!(names(&hidden).contains(&"Secret".to_owned()));
    assert!(graph.fake.folders(USER).contains(&vec!["Secret".into()]));
    assert_eq!(
        graph
            .post("/mailFolders", json!({"displayName": "secret"}))
            .await
            .0,
        409
    );
}

#[tokio::test]
async fn the_id_changes_on_move_unless_it_is_immutable() {
    let graph = start().await;
    let to = json!({"destinationId": graph.fake.add_folder(USER, &["Target"])});
    let mime = STANDARD.encode(message(Some("<a@x>"), "s", "m", &[]));

    let (_, plain) = read(
        graph
            .call(Method::POST, "/messages")
            .header("Content-Type", "text/plain")
            .body(mime.clone()),
    )
    .await;
    let old = text(&plain, "id");
    let (status, moved) = graph
        .post(&format!("/messages/{old}/move"), to.clone())
        .await;
    assert_eq!(status, 201);
    assert_ne!(text(&moved, "id"), old);
    assert_eq!(graph.get(&format!("/messages/{old}")).await.0, 404);
    assert_eq!(
        graph
            .get(&format!("/messages/{}", text(&moved, "id")))
            .await
            .0,
        200
    );

    let id = graph.draft().await;
    let (status, moved) = read(
        graph
            .call(Method::POST, &format!("/messages/{id}/move"))
            .header(IMMUTABLE.0, IMMUTABLE.1)
            .json(&to),
    )
    .await;
    assert_eq!((status, text(&moved, "id")), (201, id.clone()));
    let kept = graph.call(Method::GET, &format!("/messages/{id}"));
    assert_eq!(read(kept.header(IMMUTABLE.0, IMMUTABLE.1)).await.0, 200);
    // The header belongs to the call: without it the immutable id is unknown.
    assert_eq!(graph.get(&format!("/messages/{id}")).await.0, 404);
    assert!(
        graph
            .fake
            .folder(USER, &["Target"])
            .iter()
            .any(|m| m.id == id)
    );
}

#[tokio::test]
async fn mime_makes_a_draft_and_other_bodies_are_refused() {
    let graph = start().await;
    let mime = message(Some("<m1@example.com>"), "Offer", "m", &[]);

    let (status, body) = graph.import(&mime).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["isDraft"], true);
    assert_eq!(body["isRead"], true);
    assert_eq!(body["internetMessageId"], "<m1@example.com>");
    assert_eq!(body["subject"], "Offer");
    assert_eq!(body["sentDateTime"], "2024-01-01T00:00:00Z");
    let received = text(&body, "receivedDateTime");
    assert!(received.as_str() > "2026-01-01T00:00:00Z", "{received}");
    assert_eq!(body["createdDateTime"], received.as_str());

    let drafts = graph.fake.folder(USER, &["Drafts"]);
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].is_draft);
    assert_eq!(drafts[0].mime, mime);
    assert_eq!(drafts[0].received, Some(received));

    // A move keeps the draft mark.
    let (_, moved) = read(
        graph
            .call(
                Method::POST,
                &format!("/messages/{}/move", text(&body, "id")),
            )
            .header(IMMUTABLE.0, IMMUTABLE.1)
            .json(&json!({"destinationId": "inbox"})),
    )
    .await;
    assert_eq!(moved["isDraft"], true);
    assert!(graph.fake.folder(USER, &["Inbox"])[0].is_draft);

    // No write takes a query option.
    let asked = graph
        .call(Method::POST, "/messages?$select=id")
        .header("Content-Type", "text/plain")
        .body(STANDARD.encode(&mime));
    assert_eq!(read(asked).await.0, 400);

    // Without a Message-ID header there is none.
    let (_, body) = graph.import(&message(None, "s", "m", &[])).await;
    assert_eq!(body.get("internetMessageId"), None);

    for wrong in ["not base64!", "U3ViamVjdDog\r\naGk="] {
        let (status, body) = read(
            graph
                .call(Method::POST, "/messages")
                .header("Content-Type", "text/plain")
                .body(wrong),
        )
        .await;
        assert_eq!(
            (status, code(&body)),
            (400, "ErrorMimeContentInvalidBase64String")
        );
    }
}

#[tokio::test]
async fn mime_into_a_folder_is_refused() {
    let graph = start().await;
    let (status, body) = read(
        graph
            .call(Method::POST, "/mailFolders/inbox/messages")
            .header("Content-Type", "text/plain")
            .body(STANDARD.encode("Subject: s\r\n\r\nb")),
    )
    .await;
    assert_eq!((status, code(&body)), (400, "UnableToDeserializePostBody"));
    assert!(graph.fake.folder(USER, &["Inbox"]).is_empty());
}

#[tokio::test]
async fn a_body_over_four_million_bytes_is_too_large() {
    let graph = start().await;
    let send = |size: usize| {
        graph
            .call(Method::POST, "/messages")
            .header("Content-Type", "text/plain")
            .body("A".repeat(size))
    };
    let (status, body) = read(send(4_000_001)).await;
    assert_eq!((status, code(&body)), (413, "RequestEntityTooLarge"));
    assert!(graph.fake.folder(USER, &["Drafts"]).is_empty());
    assert_eq!(read(send(4_000_000)).await.0, 201);
}

#[tokio::test]
async fn an_upload_session_takes_its_ranges_in_order() {
    let graph = start().await;
    let id = graph.draft().await;
    let open = |size: u64| {
        graph
            .call(
                Method::POST,
                &format!("/messages/{id}/attachments/createUploadSession"),
            )
            .header(IMMUTABLE.0, IMMUTABLE.1)
            .json(&json!({"AttachmentItem": {"attachmentType": "file", "name": "big.bin", "size": size}}))
    };
    let (status, body) = read(open(2_899_999)).await;
    assert_eq!(
        (status, code(&body)),
        (400, "ErrorAttachmentSizeShouldNotBeLessThanMinimumSize")
    );
    assert_eq!(read(open(2_900_000)).await.0, 201);
    assert_eq!(read(open(157_286_400)).await.0, 201);
    assert_eq!(read(open(157_286_401)).await.0, 400);

    let (status, body) = read(open(4_200_000)).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["nextExpectedRanges"], json!(["0-"]));
    let url = text(&body, "uploadUrl");
    let put = |url: &str, start: usize, size: usize| {
        graph
            .http
            .put(url)
            .header("Content-Type", "application/octet-stream")
            .header(
                "Content-Range",
                format!("bytes {start}-{}/4200000", start + size - 1),
            )
            .body(vec![7; size])
    };

    let authorized = put(&url, 0, 100).bearer_auth(&graph.token);
    assert_eq!(read(authorized).await.0, 400);
    assert_eq!(read(put(&url, 0, 4_000_001)).await.0, 400);
    assert_eq!(read(put(&url, 1, 100)).await.0, 400);
    let without_its_query = url.split('?').next().unwrap();
    assert_eq!(read(put(without_its_query, 0, 100)).await.0, 401);

    let typed = graph
        .http
        .put(&url)
        .header("Content-Type", "text/plain")
        .header("Content-Range", "bytes 0-99/4200000")
        .body(vec![7; 100]);
    assert_eq!(read(typed).await.0, 400);
    // Sent in chunks there is no Content-Length, which the page calls required.
    let chunked = put(&url, 0, 100).header("Transfer-Encoding", "chunked");
    assert_eq!(read(chunked).await.0, 400);

    // The session ends when it was said to end, however many parts follow.
    let expires = body["expirationDateTime"].clone();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (status, body) = read(put(&url, 0, 4_000_000)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["expirationDateTime"], expires);
    assert_eq!(body["nextExpectedRanges"], json!(["4000000"]));
    let last = put(&url, 4_000_000, 200_000).send().await.unwrap();
    assert_eq!(last.status(), 201);
    let location = last.headers()["location"].to_str().unwrap();
    assert!(location.contains("/Attachments('"), "{location}");
    assert_eq!(read(put(&url, 0, 100)).await.0, 404);

    assert_eq!(
        graph.fake.folder(USER, &["Drafts"])[0].attachments,
        ["big.bin"]
    );
    let seen = graph.fake.requests();
    assert!(seen.iter().any(|line| line.starts_with("PUT /upload/")));
    assert!(
        seen.iter()
            .all(|line| !line.contains(url.split("authtoken=").nth(1).unwrap()))
    );
}

#[tokio::test]
async fn a_patch_is_kept_and_sets_the_received_date() {
    let graph = start().await;
    let id = graph.draft().await;
    let patch = json!({
        "isRead": false,
        "flag": {"flagStatus": "flagged"},
        "categories": ["Work", "2026"],
        "singleValueExtendedProperties": [
            {"id": "SystemTime 0x0E06", "value": "2026-05-01T09:30:00Z"},
            {"id": KEY, "value": "9f2c"},
        ],
    });
    let send = |body: &Value| {
        graph
            .call(Method::PATCH, &format!("/messages/{id}"))
            .header(IMMUTABLE.0, IMMUTABLE.1)
            .json(body)
    };
    let (status, body) = read(send(&patch)).await;
    assert_eq!(status, 200, "{body}");

    let get = graph
        .call(Method::GET, &format!("/messages/{id}"))
        .header(IMMUTABLE.0, IMMUTABLE.1);
    let (_, body) = read(get).await;
    assert_eq!(body["receivedDateTime"], "2026-05-01T09:30:00Z");
    assert_eq!(body["isRead"], false);
    assert_eq!(body["flag"]["flagStatus"], "flagged");
    assert_eq!(body["categories"], json!(["Work", "2026"]));
    let stored = &graph.fake.folder(USER, &["Drafts"])[0];
    assert!(!stored.read);
    assert_eq!(stored.migration_key.as_deref(), Some("9f2c"));
    assert_eq!(stored.received.as_deref(), Some("2026-05-01T09:30:00Z"));
    assert_eq!(graph.fake.json_bodies("PATCH /messages/*"), [patch]);

    // Extended properties are written on a draft only.
    let arrived = graph.fake.add_message(
        USER,
        &["Inbox"],
        &message(Some("<m1@x>"), "s", "m", &[]),
        "2026-05-01T09:30:00Z",
        1,
    );
    let keyed = graph
        .call(Method::PATCH, &format!("/messages/{arrived}"))
        .header(IMMUTABLE.0, IMMUTABLE.1)
        .json(&json!({"singleValueExtendedProperties": [{"id": KEY, "value": "9f2c"}]}));
    let (status, body) = read(keyed).await;
    assert_eq!((status, code(&body)), (403, "ErrorAccessDenied"));

    // A wrong field changes nothing at all.
    for wrong in [
        json!({"isRead": true, "parentFolderId": "x"}),
        json!({"isRead": true, "flag": {"flagStatus": "on"}}),
        json!({"isRead": true, "singleValueExtendedProperties": [{"id": "Integer 0x0E07", "value": 1}]}),
    ] {
        assert_eq!(read(send(&wrong)).await.0, 400, "{wrong}");
    }
    assert!(!graph.fake.folder(USER, &["Drafts"])[0].read);
}

#[tokio::test]
async fn attachments_come_in_pages_of_ten_and_inline_ones_do_not_count() {
    let graph = start().await;
    let files: Vec<(String, usize)> = (0..12).map(|at| (format!("f{at}"), 100)).collect();
    let files: Vec<(&str, usize)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
    let many = graph.fake.add_message(
        USER,
        &["Inbox"],
        &message(Some("<many@x>"), "s", "m", &files),
        "2026-05-01T09:30:00Z",
        1,
    );
    let picture = "Subject: p\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/related; boundary=b\r\n\r\n\
        --b\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:c1\">\r\n\
        --b\r\nContent-Type: image/png\r\nContent-ID: <c1>\r\n\
        Content-Disposition: inline; filename=logo.png\r\n\r\nxxxx\r\n--b--\r\n";
    let inline = graph.fake.add_message(
        USER,
        &["Inbox"],
        picture.as_bytes(),
        "2026-05-01T09:30:00Z",
        1,
    );

    let path = |id: &str| format!("/messages/{id}/attachments");
    let get = |url: String| {
        read(
            graph
                .call(Method::GET, &url)
                .header(IMMUTABLE.0, IMMUTABLE.1),
        )
    };
    let (_, first) = get(path(&many)).await;
    assert_eq!(first["value"].as_array().unwrap().len(), 10);
    let (_, second) = get(text(&first, "@odata.nextLink")).await;
    assert_eq!(second["value"].as_array().unwrap().len(), 2);
    assert_eq!(second.get("@odata.nextLink"), None);
    assert_eq!(second["value"][1]["name"], "f11");
    // Microsoft reports more than the bytes of the file.
    assert!(second["value"][1]["size"].as_u64().unwrap() > 100);
    assert!(second["value"][1]["contentBytes"].is_string());

    let (_, list) = get(path(&inline)).await;
    assert_eq!(list["value"][0]["isInline"], true);
    assert_eq!(list["value"][0]["contentId"], "c1");
    let (_, message) = get(format!("/messages/{inline}?$select=hasAttachments")).await;
    assert_eq!(message["hasAttachments"], false);
    let (_, message) = get(format!("/messages/{many}?$select=hasAttachments")).await;
    assert_eq!(message["hasAttachments"], true);

    // `contentId` is not on the base type (GRAPH-39).
    let (status, _) = get(format!("{}?$select=name,contentId", path(&many))).await;
    assert_eq!(status, 400);
    let (status, body) = get(format!("{}?$select=name,size,contentType", path(&many))).await;
    assert_eq!(status, 200);
    assert_eq!(body["value"][0].get("contentBytes"), None);

    // One JSON post adds one.
    let (status, body) = read(
        graph
            .call(Method::POST, &path(&inline))
            .header(IMMUTABLE.0, IMMUTABLE.1)
            .json(&json!({
                "@odata.type": "#microsoft.graph.fileAttachment", "name": "a.pdf",
                "contentType": "application/pdf", "isInline": false, "contentId": null,
                "contentBytes": STANDARD.encode("pdf"),
            })),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    // A file may be empty.
    let (status, body) = read(
        graph
            .call(Method::POST, &path(&inline))
            .header(IMMUTABLE.0, IMMUTABLE.1)
            .json(&json!({
                "@odata.type": "#microsoft.graph.fileAttachment",
                "name": "empty", "contentBytes": "",
            })),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    let stored = graph.fake.folder(USER, &["Inbox"]);
    assert_eq!(stored[1].attachments, ["logo.png", "a.pdf", "empty"]);
}

#[tokio::test]
async fn a_folder_without_a_name_is_not_made() {
    let graph = start().await;
    let before = graph.fake.folders(USER);
    let (status, body) = graph.post("/mailFolders", json!({"displayName": ""})).await;
    assert_eq!((status, code(&body)), (400, "ErrorInvalidRequest"));
    assert_eq!(graph.fake.folders(USER), before);
}

#[tokio::test]
async fn a_list_filters_by_key_and_message_id_and_expands_the_key() {
    let graph = start().await;
    for id in ["<m1@contoso.com>", "<o'brien+1@x.com>"] {
        graph.fake.add_message(
            USER,
            &["Inbox"],
            &message(Some(id), "s", "m", &[]),
            "2026-05-01T09:30:00Z",
            5_242_880,
        );
    }
    let id = graph.draft().await;
    let keyed = json!({"singleValueExtendedProperties": [{"id": KEY, "value": "abc"}]});
    let patched = graph
        .call(Method::PATCH, &format!("/messages/{id}"))
        .header(IMMUTABLE.0, IMMUTABLE.1)
        .json(&keyed);
    assert_eq!(read(patched).await.0, 200);

    let list = async |folder: &str, pairs: &[(&str, &str)]| {
        let get = |url: String| {
            read(
                graph
                    .call(Method::GET, &url)
                    .header(IMMUTABLE.0, IMMUTABLE.1),
            )
        };
        let url = format!("/mailFolders/{folder}/messages{}", query(pairs));
        let (status, body) = get(url).await;
        if status != 200 || !pairs.iter().any(|(key, _)| *key == "$filter") {
            return (status, body);
        }
        // With a filter the first page holds nothing: the hits are behind its link.
        assert_eq!(body["value"], json!([]), "{body}");
        get(text(&body, "@odata.nextLink")).await
    };
    // A line break and the outer brackets inside the filter.
    let by_key = format!(
        "singleValueExtendedProperties/Any(ep: ep/id eq '{KEY}'\n      and ep/value eq 'abc')"
    );
    let (status, body) = list("drafts", &[("$select", "id"), ("$filter", &by_key)]).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["value"], json!([{"id": id, "@odata.etag": "W/\"1\""}]));
    let (_, body) = list("inbox", &[("$filter", &by_key)]).await;
    assert_eq!(body["value"], json!([]));

    for (wanted, found) in [
        ("<m1@contoso.com>", 1),
        ("<o''brien+1@x.com>", 1),
        ("m1@contoso.com", 0),
    ] {
        let filter = format!("internetMessageId eq '{wanted}'");
        let (_, body) = list("inbox", &[("$filter", &filter), ("$top", "1")]).await;
        assert_eq!(body["value"].as_array().unwrap().len(), found, "{wanted}");
    }
    let window =
        "receivedDateTime ge 2026-05-01T09:30:00Z and receivedDateTime lt 2026-05-02T00:00:00Z";
    let (_, body) = list("inbox", &[("$filter", window)]).await;
    assert_eq!(body["value"].as_array().unwrap().len(), 2);

    let expand = format!("singleValueExtendedProperties($filter=id eq '{KEY}')");
    let (_, body) = list("drafts", &[("$select", "id"), ("$expand", &expand)]).await;
    assert_eq!(
        body["value"][0]["singleValueExtendedProperties"],
        json!([{"id": KEY, "value": "abc"}])
    );
    let size = "singleValueExtendedProperties($filter=id eq 'Integer 0x0E08')";
    let (_, body) = list("inbox", &[("$expand", size)]).await;
    assert_eq!(
        body["value"][0]["singleValueExtendedProperties"][0]["value"],
        "5242880"
    );

    // What the fake does not know, it refuses, also on an empty list.
    for pairs in [
        ("$filter", "subject eq 's'"),
        ("$select", "id,size"),
        ("$orderby", "subject"),
        ("$top", "1001"),
    ] {
        assert_eq!(list("junkemail", &[pairs]).await.0, 400, "{pairs:?}");
    }
}

/// learn.microsoft.com/graph/api/user-list-messages
#[tokio::test]
async fn a_list_in_the_order_of_a_date_begins_its_filter_with_that_date() {
    let graph = start().await;
    for (subject, received) in [
        ("second", "2026-05-02T00:00:00Z"),
        ("first", "2026-05-01T00:00:00Z"),
    ] {
        let raw = message(Some(&format!("<{subject}@contoso.com>")), subject, "m", &[]);
        graph.fake.add_message(USER, &["Inbox"], &raw, received, 1);
    }
    let order = ("$orderby", "receivedDateTime");
    let url = |pairs: &[(&str, &str)]| format!("/mailFolders/inbox/messages{}", query(pairs));
    let (_, body) = read(graph.call(Method::GET, &url(&[order]))).await;
    let subjects = [&body["value"][0]["subject"], &body["value"][1]["subject"]];
    assert_eq!(subjects, ["first", "second"]);

    let by_id = "internetMessageId eq '<first@contoso.com>'";
    let since = "receivedDateTime ge 2026-05-01T00:00:00Z";
    for (filter, status) in [(by_id, 400), (since, 200)] {
        let pairs = [order, ("$filter", filter)];
        let (answered, body) = read(graph.call(Method::GET, &url(&pairs))).await;
        assert_eq!(answered, status, "{filter}: {body}");
        if status == 400 {
            assert_eq!(body["error"]["code"], "InefficientFilter");
        }
    }
}

#[tokio::test]
async fn delete_moves_to_deleted_items_and_permanent_delete_hides() {
    let graph = start().await;
    let (first, second) = (graph.draft().await, graph.draft().await);
    let call =
        |method, url: String| read(graph.call(method, &url).header(IMMUTABLE.0, IMMUTABLE.1));

    let (status, _) = call(Method::DELETE, format!("/messages/{first}")).await;
    assert_eq!(status, 204);
    assert_eq!(graph.fake.folder(USER, &["Deleted Items"])[0].id, first);

    let url = format!("/messages/{second}/permanentDelete");
    let with_body = graph
        .call(Method::POST, &url)
        .header(IMMUTABLE.0, IMMUTABLE.1)
        .json(&json!({}));
    assert_eq!(read(with_body).await.0, 400);
    assert_eq!(call(Method::POST, url).await.0, 204);
    assert!(graph.fake.folder(USER, &["Drafts"]).is_empty());
    assert_eq!(graph.fake.folder(USER, &["Deleted Items"]).len(), 1);
    // Its id still answers, with a folder that nobody can see, and nothing can be done with it.
    let (status, removed) = call(Method::GET, format!("/messages/{second}")).await;
    assert_eq!((status, text(&removed, "id")), (200, second.clone()));
    let folder = text(&removed, "parentFolderId");
    assert_eq!(graph.get(&format!("/mailFolders/{folder}")).await.0, 404);
    let shown = graph.all("/mailFolders?includeHiddenFolders=true").await;
    assert!(shown.iter().all(|f| text(f, "id") != folder));
    for (method, path, body) in [
        (Method::PATCH, "", json!({"isRead": true})),
        (Method::POST, "/move", json!({"destinationId": "inbox"})),
        (Method::POST, "/permanentDelete", Value::Null),
    ] {
        let request = graph.call(method, &format!("/messages/{second}{path}"));
        let mut request = request.header(IMMUTABLE.0, IMMUTABLE.1);
        if !body.is_null() {
            request = request.json(&body);
        }
        let (status, body) = read(request).await;
        assert_eq!((status, code(&body)), (404, "ErrorItemNotFound"), "{path}");
    }

    // `remove` is for the test: gone, with no trace in Deleted Items.
    graph.fake.remove(USER, &["Deleted Items"], &first);
    assert!(graph.fake.folder(USER, &["Deleted Items"]).is_empty());
}

#[tokio::test]
async fn a_removal_that_names_a_folder_finds_only_what_is_there() {
    let graph = start().await;
    let id = graph.draft().await;
    let remove = |folder| {
        let url = format!("/mailFolders/{folder}/messages/{id}/permanentDelete");
        let request = graph.call(Method::POST, &url);
        read(request.header(IMMUTABLE.0, IMMUTABLE.1))
    };
    let (status, body) = remove("inbox").await;
    assert_eq!((status, code(&body)), (404, "ErrorItemNotFound"));
    assert_eq!(graph.fake.folder(USER, &["Drafts"]).len(), 1);
    assert_eq!(remove("drafts").await.0, 204);
    assert_eq!(graph.fake.folder(USER, &["Drafts"]).len(), 0);
}

#[tokio::test]
async fn one_secret_gets_a_token_and_a_call_needs_it() {
    let graph = start().await;
    let reply = token(&graph.http, &graph.base, "wrong").await;
    assert_eq!(reply.status(), 401);
    let body: Value = reply.json().await.unwrap();
    assert_eq!(body["error"], "invalid_client");
    let description = text(&body, "error_description");
    assert!(description.contains(FakeGraph::TENANT) && description.contains("hunter2"));

    let url = format!("{}/v1.0/users/{USER}/mailFolders", graph.base);
    for request in [graph.http.get(&url), graph.http.get(&url).bearer_auth("x")] {
        let (status, body) = read(request).await;
        assert_eq!((status, code(&body)), (401, "InvalidAuthenticationToken"));
    }
    let (status, _) = graph.get("/mailFolders").await;
    assert_eq!(status, 200);
    let other = format!("{}/v1.0/users/nobody@x/mailFolders", graph.base);
    assert_eq!(graph.get(&other).await.0, 404);
}

#[tokio::test]
async fn every_fault_body_holds_text_that_must_not_leak() {
    let graph = start().await;
    for (status, name) in [
        (400, "ErrorInvalidRequest"),
        (401, "InvalidAuthenticationToken"),
        (403, "ErrorAccessDenied"),
        (404, "ErrorItemNotFound"),
        (413, "RequestEntityTooLarge"),
        (429, "ApplicationThrottled"),
        (502, "BadGateway"),
        (503, "ServiceUnavailable"),
        (507, "ErrorQuotaExceeded"),
    ] {
        graph
            .fake
            .fault("POST /mailFolders", 1, Fault::Status(status));
        let (got, body) = graph
            .post("/mailFolders", json!({"displayName": "N"}))
            .await;
        assert_eq!((got, code(&body)), (status, name));
        let text = body["error"]["message"].as_str().unwrap();
        assert!(text.contains(FakeGraph::TENANT) && text.contains("hunter2"));
    }
    // None of them made the folder.
    assert!(!graph.fake.folders(USER).contains(&vec!["N".into()]));
}

#[tokio::test]
async fn retry_after_is_sent_as_given() {
    let graph = start().await;
    for given in ["30", "Thu, 24 Dec 2026 12:00:30 GMT"] {
        let fault = Fault::StatusWithRetryAfter(429, given.to_owned());
        graph.fake.fault("GET /mailFolders", 1, fault);
        let reply = graph
            .call(Method::GET, "/mailFolders")
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 429);
        assert_eq!(reply.headers()["retry-after"], given);
    }
}

#[tokio::test]
async fn a_search_folder_is_in_the_top_list() {
    let graph = start().await;
    let id = graph.fake.add_message(
        USER,
        &["Inbox"],
        &message(Some("<m1@x>"), "s", "m", &[]),
        "2026-05-01T09:30:00Z",
        1,
    );
    graph.fake.add_search_folder(USER, "Unread", &[&id]);

    let top = graph
        .all("/mailFolders?$select=id,displayName,parentFolderId")
        .await;
    let search = top.iter().find(|f| f["displayName"] == "Unread").unwrap();
    assert_eq!(search["@odata.type"], "#microsoft.graph.mailSearchFolder");
    let typed = top.iter().filter(|f| f.get("@odata.type").is_some());
    assert_eq!(typed.count(), 1);
    let url = format!("/mailFolders/{}/messages", text(search, "id"));
    let listed = read(
        graph
            .call(Method::GET, &url)
            .header(IMMUTABLE.0, IMMUTABLE.1),
    )
    .await;
    assert_eq!(listed.1["value"][0]["id"], id.as_str());

    // Neither into the search folder nor into the root that no list shows.
    for folder in [text(search, "id"), text(search, "parentFolderId")] {
        let moved = graph
            .call(Method::POST, &format!("/messages/{id}/move"))
            .header(IMMUTABLE.0, IMMUTABLE.1)
            .json(&json!({"destinationId": folder}));
        assert_eq!(read(moved).await.0, 400);
    }
    let moved = graph
        .call(Method::POST, &format!("/messages/{id}/move"))
        .header(IMMUTABLE.0, IMMUTABLE.1)
        .json(&json!({"destinationId": "msgfolderroot"}));
    assert_eq!(read(moved).await.0, 400);
}

#[tokio::test]
async fn apply_then_status_changes_and_answers_with_the_status() {
    let graph = start().await;
    let fault = Fault::ApplyThenStatus(503, "1".to_owned());
    graph.fake.fault("POST /messages", 1, fault);
    let import = graph
        .call(Method::POST, "/messages")
        .header("Content-Type", "text/plain")
        .body(STANDARD.encode("Subject: s\r\n\r\nb"));
    let answer = import.send().await.unwrap();
    assert_eq!(answer.status(), 503);
    assert_eq!(answer.headers()["Retry-After"], "1");
    assert_eq!(graph.fake.folder(USER, &["Drafts"]).len(), 1);
}

#[tokio::test]
async fn apply_then_drop_changes_and_cuts_the_connection() {
    let graph = start().await;
    let send = || {
        graph
            .call(Method::POST, "/messages")
            .header("Content-Type", "text/plain")
            .body(STANDARD.encode("Subject: s\r\n\r\nb"))
            .send()
    };
    graph.fake.fault("POST /messages", 1, Fault::ApplyThenDrop);
    let error = send().await.unwrap_err();
    assert!(error.status().is_none(), "{error}");
    assert_eq!(graph.fake.folder(USER, &["Drafts"]).len(), 1);

    graph.fake.fault("POST /messages", 1, Fault::DropConnection);
    let error = send().await.unwrap_err();
    assert!(error.status().is_none(), "{error}");
    assert_eq!(graph.fake.folder(USER, &["Drafts"]).len(), 1);

    // Also the answers that are 204 or hold no body.
    let lost = async |pattern: &str, request: RequestBuilder| {
        graph.fake.fault(pattern, 1, Fault::ApplyThenDrop);
        let answer = request.header(IMMUTABLE.0, IMMUTABLE.1).send().await;
        assert!(
            answer.as_ref().is_err_and(|e| e.status().is_none()),
            "{pattern}: {answer:?}"
        );
    };
    let (first, second) = (graph.draft().await, graph.draft().await);

    let patch = graph
        .call(Method::PATCH, &format!("/messages/{first}"))
        .json(&json!({"categories": ["Work"]}));
    lost("PATCH /messages/*", patch).await;
    let get = graph
        .call(Method::GET, &format!("/messages/{first}"))
        .header(IMMUTABLE.0, IMMUTABLE.1);
    assert_eq!(read(get).await.1["categories"], json!(["Work"]));

    let open = graph
        .call(
            Method::POST,
            &format!("/messages/{first}/attachments/createUploadSession"),
        )
        .header(IMMUTABLE.0, IMMUTABLE.1)
        .json(&json!({"AttachmentItem": {"attachmentType": "file", "name": "big.bin", "size": 2_900_000}}));
    let url = text(&read(open).await.1, "uploadUrl");
    let put = graph
        .http
        .put(url)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Range", "bytes 0-2899999/2900000")
        .body(vec![7; 2_900_000]);
    lost("PUT /upload/*", put).await;

    let moved = graph
        .call(Method::POST, &format!("/messages/{first}/move"))
        .json(&json!({"destinationId": "inbox"}));
    lost("POST /messages/*/move", moved).await;
    let inbox = graph.fake.folder(USER, &["Inbox"]);
    assert_eq!(inbox[0].id, first);
    assert_eq!(inbox[0].attachments, ["big.bin"]);
    assert!(inbox[0].files[0].bytes == vec![7; 2_900_000]);

    let delete = graph.call(Method::DELETE, &format!("/messages/{first}"));
    lost("DELETE /messages/*", delete).await;
    assert_eq!(graph.fake.folder(USER, &["Deleted Items"])[0].id, first);

    let gone = format!("/messages/{second}/permanentDelete");
    lost(
        "POST /messages/*/permanentDelete",
        graph.call(Method::POST, &gone),
    )
    .await;
    // Only the draft of the import is left.
    assert_eq!(graph.fake.folder(USER, &["Drafts"]).len(), 1);
}

#[tokio::test]
async fn an_unknown_path_is_404_and_recorded_without_secrets() {
    let graph = start().await;
    for (method, path) in [
        (Method::GET, "/events"),
        (Method::PUT, "/mailFolders/inbox"),
    ] {
        assert_eq!(read(graph.call(method, path)).await.0, 404);
    }
    let beta = format!("{}/beta/users/{USER}/messages?$top=1", graph.base);
    assert_eq!(graph.get(&beta).await.0, 404);
    assert_eq!(
        graph.fake.requests(),
        [
            format!("POST /{}/oauth2/v2.0/token", FakeGraph::TENANT),
            format!("GET /v1.0/users/{USER}/events"),
            format!("PUT /v1.0/users/{USER}/mailFolders/inbox"),
            format!("GET /beta/users/{USER}/messages?$top=1"),
        ]
    );
}

#[tokio::test]
async fn faults_come_in_order_and_a_request_goes_on_when_the_client_leaves() {
    let graph = start().await;
    graph
        .fake
        .fault("GET /mailFolders/*", 2, Fault::Status(502));
    graph
        .fake
        .fault("GET /mailFolders/*", 1, Fault::Status(503));
    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(graph.get("/mailFolders/inbox").await.0);
    }
    assert_eq!(seen, [502, 502, 503, 200]);
    // `*` is one segment, and the method counts.
    graph
        .fake
        .fault("POST /mailFolders/*", 1, Fault::Status(502));
    assert_eq!(graph.get("/mailFolders/inbox").await.0, 200);
    assert_eq!(graph.get("/mailFolders").await.0, 200);
    assert_eq!(graph.fake.most_open_requests(), 1);

    graph
        .fake
        .fault("*", 3, Fault::Delay(Duration::from_millis(300)));
    let started = std::time::Instant::now();
    let (a, b) = tokio::join!(graph.get("/mailFolders"), graph.get("/mailFolders"));
    assert_eq!((a.0, b.0), (200, 200));
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(graph.fake.most_open_requests(), 2);

    let left = graph
        .call(Method::POST, "/messages")
        .header("Content-Type", "text/plain")
        .body(STANDARD.encode("Subject: s\r\n\r\nb"))
        .timeout(Duration::from_millis(50))
        .send()
        .await;
    assert!(left.unwrap_err().is_timeout());
    assert!(graph.fake.folder(USER, &["Drafts"]).is_empty());
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(graph.fake.folder(USER, &["Drafts"]).len(), 1);
}

#[tokio::test]
async fn a_token_is_for_one_tenant_and_one_scope() {
    let graph = start().await;
    let scope = "https://graph.microsoft.com/.default";
    for (tenant, scope, wanted) in [
        (FakeGraph::CLIENT, scope, (401, "invalid_client")),
        (FakeGraph::TENANT, "User.Read", (400, "invalid_scope")),
    ] {
        let request = graph
            .http
            .post(format!("{}/{tenant}/oauth2/v2.0/token", graph.base))
            .form(&[
                ("client_id", FakeGraph::CLIENT),
                ("scope", scope),
                ("client_secret", FakeGraph::SECRET),
                ("grant_type", "client_credentials"),
            ]);
        let (status, body) = read(request).await;
        assert_eq!((status, text(&body, "error").as_str()), wanted);
    }
}

#[tokio::test]
#[should_panic(expected = "the method in capitals")]
async fn a_fault_with_a_method_in_small_letters_is_refused() {
    let fake = FakeGraph::start().await;
    fake.fault("get /mailFolders", 1, Fault::Status(502));
}

#[tokio::test]
#[should_panic(expected = "Retry-After is no header value")]
async fn a_fault_with_a_retry_after_that_is_no_header_value_is_refused() {
    let fake = FakeGraph::start().await;
    let fault = Fault::StatusWithRetryAfter(429, "30\n".to_owned());
    fake.fault("GET /mailFolders", 1, fault);
}

#[tokio::test]
async fn an_encoded_path_matches_its_pattern_and_its_route() {
    let graph = start().await;
    let id = graph.draft().await;
    let sent = id.replace('=', "%3D");
    assert_ne!(sent, id);
    graph
        .fake
        .fault(&format!("GET /messages/{id}"), 1, Fault::Status(502));
    let get = |path: String| {
        read(
            graph
                .call(Method::GET, &path)
                .header(IMMUTABLE.0, IMMUTABLE.1),
        )
    };
    assert_eq!(get(format!("/messages/{sent}")).await.0, 502);
    assert_eq!(get(format!("/messages/{sent}/%24value")).await.0, 200);
    let line = format!("GET /v1.0/users/{USER}/messages/{id}/$value");
    assert_eq!(graph.fake.requests().last(), Some(&line));
}
