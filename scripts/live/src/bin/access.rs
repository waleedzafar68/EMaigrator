//! Facts A1 to A5: do the test mailboxes and accounts answer. It changes nothing.
//! `access` asks all five; `access A2 A3` asks only those, while the other half has no mailbox yet.
use io_imap::client::ImapClientAsync;
use live::{env::{hide, need}, graph, http::send, imap, seed};
use std::{process::Command, time::Duration};

const LOGIN: &str = "https://login.microsoftonline.com";
const GRAPH: &str = "https://graph.microsoft.com/v1.0";

/// The mailbox outside the scope must be refused with 403 and a code; 200 means the app can open it.
/// The refusal proves that only while the app opens `own`, a mailbox inside the scope: a new grant
/// refuses everything for up to 2 hours.
fn a3(own: u16, status: u16, code: &str) -> Result<String, String> {
    let seen = format!("{status} {code}").trim().to_owned();
    if own != 200 {
        return Err(format!("not proved: the app cannot open its own mailbox yet (the other one answered {seen})"));
    }
    if status == 403 && !code.is_empty() { Ok(seen) } else { Err(seen) }
}

/// The account is one path segment: a guest name holds `#`, which would cut the URL.
fn inbox_url(user: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(GRAPH).expect("constant URL");
    url.path_segments_mut().expect("https URL has a path").extend(["users", user, "mailFolders", "inbox"]);
    url
}

/// The code of an AWS error; the rest of the message can hold ids.
fn aws_code(stderr: &str) -> Option<&str> {
    stderr.split_once("An error occurred (")?.1.split_once(')').map(|(code, _)| code)
}

fn report(id: &str, result: Result<String, String>, failed: &mut bool) {
    match result {
        Ok(text) => println!("{id} good: {}", hide(&text)),
        Err(text) => {
            println!("{id} bad: {}", hide(&text));
            *failed = true;
        }
    }
}

/// Status and error code of `GET /users/{u}/mailFolders/inbox`.
async fn inbox(c: &reqwest::Client, token: &str, user: &str) -> Result<(u16, String), String> {
    let request = c.get(inbox_url(user)).bearer_auth(token);
    // The URL holds the address: it never goes into an error text.
    let r = send(request, true, 4, Duration::from_secs(60)).await.map_err(|e| e.without_url().to_string())?;
    let status = r.status().as_u16();
    let body: serde_json::Value = r.json().await.unwrap_or_default();
    Ok((status, body["error"]["code"].as_str().unwrap_or_default().to_owned()))
}

async fn folders(account: &(String, String, String), examine: bool) -> Result<String, Box<dyn std::error::Error>> {
    let (region, user, password) = account;
    let mut c = imap::workmail(region, user, password).await?;
    if !examine {
        return seed::counts(&mut c).await;
    }
    c.examine(io_imap::types::mailbox::Mailbox::Inbox, Default::default()).await?;
    Ok("LOGIN and EXAMINE INBOX answered OK".to_owned())
}

fn aws(args: &[&str]) -> Result<(), String> {
    let o = Command::new("aws").args(args).output().map_err(|e| format!("aws did not start: {e}"))?;
    if o.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&o.stderr);
    Err(aws_code(&stderr).map_or_else(|| format!("aws ended with {}", o.status), str::to_owned))
}

#[tokio::main]
async fn main() {
    const ALL: [&str; 5] = ["A1", "A2", "A3", "A4", "A5"];
    let asked: Vec<String> = std::env::args().skip(1).collect();
    if asked.iter().any(|a| !ALL.contains(&a.as_str())) {
        eprintln!("usage: access [A1] [A2] [A3] [A4] [A5]");
        std::process::exit(2);
    }
    let want = |id: &str| asked.is_empty() || asked.iter().any(|a| a == id);

    // Every needed variable is read before any server is asked.
    let app = (want("A2") || want("A3"))
        .then(|| (need("LIVE_GRAPH_TENANT_ID"), need("LIVE_GRAPH_CLIENT_ID"), need("LIVE_GRAPH_CLIENT_SECRET")));
    let inside = want("A2").then(|| [need("LIVE_GRAPH_ACCOUNT"), need("LIVE_GRAPH_SECOND_ACCOUNT")]);
    let outside = want("A3").then(|| (need("LIVE_GRAPH_ACCOUNT"), need("LIVE_GRAPH_BLOCKED_ACCOUNT")));
    let workmail = (want("A1") || want("A4"))
        .then(|| (need("LIVE_WORKMAIL_REGION"), need("LIVE_WORKMAIL_ACCOUNT"), need("LIVE_WORKMAIL_PASSWORD")));
    let cloud = want("A5").then(|| {
        need("AWS_PROFILE"); // without it the aws program would use the default account
        (need("LIVE_WORKMAIL_REGION"), need("LIVE_WORKMAIL_ORG_ID"), need("LIVE_EXPORT_BUCKET"))
    });
    let mut failed = false;

    if let Some((tenant, id, secret)) = &app {
        let c = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().expect("HTTP client");
        let token = graph::token(&c, LOGIN, tenant, id, secret)
            .await
            .map(|t| t.access_token)
            .map_err(|e| format!("no token: {}", e.without_url()));
        if let Some(users) = &inside {
            let result = async {
                let token = token.as_ref().map_err(String::clone)?;
                let mut seen = Vec::new();
                let mut good = true;
                for user in users {
                    let (status, code) = inbox(&c, token, user).await?;
                    good &= status == 200;
                    seen.push(format!("{status} {code}").trim().to_owned());
                }
                let seen = seen.join(", ");
                if good { Ok(seen) } else { Err(seen) }
            };
            report("A2", result.await, &mut failed);
        }
        if let Some((own, blocked)) = &outside {
            let result = async {
                let token = token.as_ref().map_err(String::clone)?;
                let (own, _) = inbox(&c, token, own).await?;
                let (status, code) = inbox(&c, token, blocked).await?;
                a3(own, status, &code)
            };
            report("A3", result.await, &mut failed);
        }
    }
    if let Some(account) = &workmail {
        for (id, examine) in [("A1", true), ("A4", false)] {
            if want(id) {
                let result = match tokio::time::timeout(Duration::from_secs(60), folders(account, examine)).await {
                    Ok(r) => r.map_err(|e| imap::describe(&*e)),
                    Err(_) => Err("no answer within 60 s".to_owned()),
                };
                report(id, result, &mut failed);
            }
        }
    }
    if let Some((region, org, bucket)) = &cloud {
        let calls = [
            ("describe-organization", aws(&["workmail", "describe-organization", "--organization-id", org, "--region", region])),
            ("get-bucket-location", aws(&["s3api", "get-bucket-location", "--bucket", bucket])),
        ];
        let good = calls.iter().all(|(_, r)| r.is_ok());
        let seen = calls
            .map(|(name, r)| format!("{name} {}", r.map_or_else(|e| e, |()| "answered".to_owned())))
            .join(", ");
        report("A5", if good { Ok(seen) } else { Err(seen) }, &mut failed);
    }
    std::process::exit(failed.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a3_needs_an_open_own_mailbox_and_a_refusal_with_a_code() {
        assert_eq!(a3(200, 403, "ErrorAccessDenied"), Ok("403 ErrorAccessDenied".to_owned()));
        for own in [403, 401, 404] {
            let e = a3(own, 403, "ErrorAccessDenied").unwrap_err();
            assert!(e.starts_with("not proved: the app cannot open its own mailbox yet"), "{e}");
        }
        assert!(a3(200, 200, "").is_err());
        assert!(a3(200, 403, "").is_err());
        assert!(a3(200, 404, "ErrorItemNotFound").is_err());
    }

    #[test]
    fn the_account_is_one_path_segment() {
        let url = inbox_url("a_b.example.com#EXT#/x?y@example.com");
        assert!(url.as_str().ends_with("/v1.0/users/a_b.example.com%23EXT%23%2Fx%3Fy@example.com/mailFolders/inbox"), "{url}");
    }

    #[test]
    fn aws_errors_keep_only_their_code() {
        let e = "\nAn error occurred (EntityNotFoundException) when calling the DescribeOrganization operation: m-0 is unknown";
        assert_eq!(aws_code(e), Some("EntityNotFoundException"));
        assert_eq!(aws_code("Unable to locate credentials"), None);
    }
}
