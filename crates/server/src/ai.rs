//! Asks a model on the operator's own machine what an error code could mean (F-20). Only the code leaves the program, and
//! the answer is only shown: nothing stores it or acts on it.

use std::time::Duration;

use emaigrator_core::{AiSettings, ErrorCode, explain as rule_of};
use reqwest::{Client, Response, redirect::Policy, retry};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout, timeout_at},
};
use tracing::Instrument;

use crate::{report::pdf::turns_text, router::ANSWER_TIME};

/// For everything, also the wait for the turn.
pub(crate) const LIMIT: Duration = Duration::from_secs(50);
const _: () = assert!(LIMIT.as_secs() < ANSWER_TIME.as_secs());
/// After `LIMIT`. Longer than that, a server that hangs would keep the help from everybody.
const LOADING: Duration = Duration::from_secs(120);
const MOST_READ: usize = 64 * 1024;
/// Their rules fit any refusal and tell nothing about the cause. `AskLocalAi.tsx` has the same list, for the button.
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

/// `None`: no usable answer within `limit`. One question at a time, because a small machine answers slowly. Known limit: the
/// turns go by time only, so one person who asks again and again can keep all others waiting.
pub async fn ask(limit: Duration, ai: &AiSettings, code: &ErrorCode) -> Option<Answer> {
    static ONE_QUESTION: Semaphore = Semaphore::const_new(1);
    let until = Instant::now() + limit;
    let Ok(turn) = timeout_at(until, ONE_QUESTION.acquire()).await else {
        tracing::warn!("the AI server was busy with another question for {limit:?}");
        return None;
    };
    let turn = turn.ok()?;
    let (ai, code) = (ai.clone(), code.clone());
    let mut question = Box::pin(async move {
        let _turn = turn;
        explain(&client(&ai)?, &ai, &code).await
    });
    if let Ok(answer) = timeout_at(until, &mut question).await {
        return answer;
    }
    tracing::warn!("the AI server gave no answer within {limit:?}");
    // Ollama stops loading a model when nobody waits for it. So this question waits on, and a later one finds the model
    // loaded. It keeps its turn. A person who leaves earlier ends it.
    tokio::spawn(timeout(LOADING, question).in_current_span());
    None
}

fn client(ai: &AiSettings) -> Option<Client> {
    let mut client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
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
        "messages": [{ "role": "system", "content": PROMPT }, { "role": "user", "content": code.side().0 }],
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

/// One line, without signs that turn the text around. `None` when it has no letter and no digit, or more than `most` signs.
fn clean(text: &str, most: usize) -> Option<String> {
    let parts =
        text.split(|sign: char| sign.is_whitespace() || sign.is_control() || turns_text(sign));
    let parts: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
    let line = parts.join(" ");
    let is_seen = line.chars().any(char::is_alphanumeric);
    (is_seen && line.chars().count() <= most).then_some(line)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use emaigrator_core::ERROR_RULES;

    use super::*;

    /// The public codes whose text says what is wrong. A model would only guess at what the program knows.
    const TELLS_THE_CAUSE: &str = "
        IMAP_AUTH_FAILED IMAP_TLS_FAILED IMAP_HOST_BLOCKED IMAP_SETTINGS_INVALID IMAP_THROTTLED IMAP_LIMIT_REACHED
        IMAP_MAILBOX_FULL IMAP_MESSAGE_TOO_LARGE IMAP_FOLDER_NOT_FOUND IMAP_FOLDER_LIST_UNREADABLE
        IMAP_FOLDER_LIST_TOO_BIG IMAP_FOLDER_RENUMBERED IMAP_UNAVAILABLE IMAP_COMMAND_NOT_UNDERSTOOD
        IMAP_FOLDER_NOT_CREATED IMAP_TEST_FOLDER_LEFT IMAP_CANNOT_ADD_ATTACHMENT IMAP_MESSAGE_NOT_GIVEN GRAPH_THROTTLED
        GRAPH_MAILBOX_FULL GRAPH_MESSAGE_UNREADABLE GRAPH_VIRUS_FOUND GRAPH_MESSAGE_TOO_LARGE
        GRAPH_RECIPIENT_INVALID GRAPH_DETAIL_REFUSED GRAPH_CHANGED_MEANWHILE GRAPH_FOLDER_NAME_TAKEN
        GRAPH_FOLDER_NOT_CREATED GRAPH_FOLDER_GONE GRAPH_MAILBOX_NOT_OPEN GRAPH_MAILBOX_MOVING
        GRAPH_REQUEST_NOT_UNDERSTOOD GRAPH_TEMPORARY_FAULT GRAPH_SIGN_IN_REFUSED GRAPH_WRITE_CHECK_FAILED
        GRAPH_ACCESS_DENIED GRAPH_ATTACHMENT_FAILED GRAPH_SIGNED_MESSAGE_TOO_LARGE GRAPH_NOT_FOUND
        GRAPH_NOT_A_MESSAGE GRAPH_SETTINGS_INVALID GRAPH_ADDRESS_REFUSED GMAIL_DAILY_LIMIT GMAIL_THROTTLED
        GMAIL_TEMPORARY_FAULT GMAIL_ADDRESS_OR_KEY_REFUSED GMAIL_ACCESS_NOT_GRANTED GMAIL_SWITCHED_OFF
        GMAIL_ACCESS_DENIED GMAIL_NOT_FOUND GMAIL_MESSAGE_TOO_LARGE GMAIL_SETTINGS_INVALID GMAIL_DATE_FROM_HEADER
        GMAIL_LABEL_REPLACED GMAIL_CANNOT_ADD_ATTACHMENT SOURCE_MESSAGE_GONE MISSING_AT_DESTINATION SOURCE_CHANGED NOT_CHECKED MAILBOX_GAVE_UP SERVER_UNREACHABLE FOLDER_PLAN_FAILED
        FOLDER_OF_OTHERS SECRET_UNREADABLE KEY_SERVICE_FAILED MESSAGE_CRASHED ATTACHMENT_UNREADABLE ATTACHMENTS_DIFFER
        SAME_MESSAGE_ID MAIL_NOT_SENT
    ";

    /// The page says "up to a minute", and a small machine needs most of it. The help page names both times.
    #[test]
    fn a_question_has_fifty_seconds_and_the_loading_two_minutes_more() {
        assert_eq!(LIMIT, Duration::from_secs(50));
        assert_eq!(LOADING, Duration::from_secs(120));
    }

    #[test]
    fn each_general_refusal_is_in_both_lists() {
        let general = BTreeSet::from(GENERAL);
        let known: BTreeSet<_> = TELLS_THE_CAUSE.split_whitespace().collect();
        let all: BTreeSet<_> = ERROR_RULES.iter().map(|rule| rule.public_code).collect();
        assert!(general.is_disjoint(&known));
        assert_eq!(
            all,
            &general | &known,
            "does the text of the new code tell the cause? Then add it to TELLS_THE_CAUSE, else to both lists GENERAL"
        );

        let page = include_str!("../../../web/src/routes/AskLocalAi.tsx");
        let list = page.split("const GENERAL = [").nth(1).unwrap();
        let list = list.split(']').next().unwrap().split(',');
        let on_the_page: BTreeSet<_> = list.map(|code| code.trim().trim_matches('"')).collect();
        let unknown = BTreeSet::from(["UNKNOWN_ERROR"]);
        assert_eq!(on_the_page, &general | &unknown);
    }
}
