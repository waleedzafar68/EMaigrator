//! Asks a model on the operator's own machine what an error code could mean (F-20). Only the code leaves the program, and
//! the answer is only shown: nothing stores it or acts on it.

use std::time::Duration;

use emaigrator_core::{AiSettings, ErrorCode, explain as rule_of};
use reqwest::{Client, Response, redirect::Policy, retry};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{sync::Semaphore, time::timeout};

use crate::{report::pdf::turns_text, router::ANSWER_TIME};

/// For everything, also the wait for the turn.
pub(crate) const LIMIT: Duration = Duration::from_secs(50);
const _: () = assert!(LIMIT.as_secs() < ANSWER_TIME.as_secs());
const MOST_READ: usize = 64 * 1024;
/// Their rules fit any refusal and tell nothing about the cause.
const GENERAL: [&str; 3] = [
    "GRAPH_REQUEST_REFUSED",
    "GMAIL_REQUEST_REFUSED",
    "IMAP_COMMAND_REFUSED",
];
/// Tried with small models: without the form of the code they take `graph` for a diagram, and with a list of possible
/// reasons they invent some.
const PROMPT: &str = "\
You explain one error code of a program that copies mailboxes from one mail provider to another. The reader \
is an administrator who runs the program and cannot change its requests.
A code is provider:status:word. graph is Microsoft Graph (Microsoft 365), gmail is the Gmail API, imap is an \
IMAP server. The status is the HTTP status, the word is the name that the provider gives to the error. \
imap:command-no and imap:command-bad mean that the server answered NO (it could not do it) or BAD (it did \
not understand the command).
The error is about one message or one folder. Sign-in, permission, a full mailbox and too many requests have \
other codes: do not name them as a cause.
The program only reads the old mailbox. It never sends mail. Running it again is safe: mail that has arrived \
is not copied twice.
cause: say in one or two short sentences what the word describes. Read it as English: ErrorItemNotFound says \
that the item does not exist, or no longer. Name only what the word says, no list of possible reasons. Only \
for the word unknown, or without a word, say that the code does not tell the cause.
advice: one or two short sentences about what the reader can look at: open the message or folder in the old \
mailbox, run the migration again, copy this one message by hand when it fails again. There is no log that \
tells more. Never advise to delete, move or change mail.";

/// As the model has to write it. Servers differ in how strictly they apply the schema, so it is checked here once more.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub cause: String,
    pub advice: String,
}

/// No rule of the catalogue says what is behind this code, and it can be sent.
pub(crate) fn can_ask(code: &ErrorCode) -> bool {
    let has_own_rule = rule_of(code).is_some_and(|rule| !GENERAL.contains(&rule.public_code));
    // The mail server chooses the last word. `ErrorCode` turns the signs of an address or a sentence into `_`.
    let is_plain = |sign: char| sign.is_ascii_alphanumeric() || matches!(sign, ':' | '-');
    !has_own_rule && code.as_str().chars().all(is_plain)
}

/// `None`: no usable answer within `limit`. One question at a time, because a small machine answers slowly.
pub async fn ask(limit: Duration, ai: &AiSettings, code: &ErrorCode) -> Option<Answer> {
    static ONE_QUESTION: Semaphore = Semaphore::const_new(1);
    let answer = async {
        let _turn = ONE_QUESTION.acquire().await.ok()?;
        explain(&client(ai)?, ai, code).await
    };
    timeout(limit, answer).await.unwrap_or_else(|_| {
        tracing::warn!("the AI server gave no answer within {limit:?}");
        None
    })
}

fn client(ai: &AiSettings) -> Option<Client> {
    let mut client = Client::builder()
        .redirect(Policy::none())
        .retry(retry::never());
    // The proxy variables of the environment are for the way out. An `http` address is on this computer or beside it.
    if !ai.url.starts_with("https:") {
        client = client.no_proxy();
    }
    client.build().ok()
}

async fn explain(client: &Client, ai: &AiSettings, code: &ErrorCode) -> Option<Answer> {
    let body = json!({
        "model": ai.model, "temperature": 0, "max_tokens": 400, "stream": false,
        // These models think at first by default, and that takes longer than a person waits.
        "reasoning_effort": "none",
        "messages": [{ "role": "system", "content": PROMPT }, { "role": "user", "content": code.as_str() }],
        "response_format": { "type": "json_schema", "json_schema": { "name": "explanation", "strict": true, "schema": {
            "type": "object", "additionalProperties": false, "required": ["cause", "advice"],
            "properties": { "cause": { "type": "string" }, "advice": { "type": "string" } },
        } } },
    });
    let url = format!("{}/chat/completions", ai.url.trim_end_matches('/'));
    let mut request = client.post(url).json(&body);
    if let Some(key) = &ai.api_key {
        request = request.bearer_auth(key.expose_secret());
    }
    let Ok(answer) = request.send().await else {
        tracing::warn!("the AI server cannot be reached");
        return None;
    };
    // Never its text.
    let status = answer.status();
    let usable = if status.is_success() {
        read(answer).await
    } else {
        None
    };
    if usable.is_none() {
        tracing::warn!(
            status = status.as_u16(),
            "the AI server gave no usable answer"
        );
    }
    usable
}

async fn read(mut answer: Response) -> Option<Answer> {
    let mut body = Vec::new();
    while let Some(part) = answer.chunk().await.ok()? {
        if body.len() + part.len() > MOST_READ {
            return None;
        }
        body.extend_from_slice(&part);
    }
    let body: Value = serde_json::from_slice(&body).ok()?;
    let text = body["choices"][0]["message"]["content"].as_str()?;
    let answer: Answer = serde_json::from_str(text).ok()?;
    Some(Answer {
        cause: clean(&answer.cause, 400)?,
        advice: clean(&answer.advice, 600)?,
    })
}

/// One line, without signs that turn the text around. `None` when nothing is left or more than `most` letters.
fn clean(text: &str, most: usize) -> Option<String> {
    let parts =
        text.split(|sign: char| sign.is_whitespace() || sign.is_control() || turns_text(sign));
    let parts: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
    let line = parts.join(" ");
    (1..=most).contains(&line.chars().count()).then_some(line)
}
