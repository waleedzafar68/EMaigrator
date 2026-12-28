# Gmail: what works and how it is tested

Version 0.2.0 does not offer Gmail. The part that reads a Gmail mailbox is written and tested against a fake Google, and it
is switched off. The part that writes to Gmail is not there. Nothing has run against a real Google Workspace yet.

`providers()` in `crates/connectors/src/provider.rs` decides what is offered. Gmail joins that list after a copy from a
real mailbox.

## Sign-in

The program signs in as a service account that an administrator allows to act for the mailboxes of a Google Workspace
("domain-wide delegation"). A private `@gmail.com` mailbox has no such administrator, so it cannot be read this way.

- The secret is the whole text of the JSON key file of the service account.
- `accountEmail` or the pair of mailboxes says whose mail is read.
- The program always asks the token server of Google. An address in the key file is ignored.

It asks for the smallest rights, for each side on its own (`scope` in `crates/connectors/src/gmail/auth.rs`):

| Side | Scopes |
|---|---|
| Old mailbox | `https://www.googleapis.com/auth/gmail.readonly` |
| New mailbox, planned | `https://www.googleapis.com/auth/gmail.insert`, `https://www.googleapis.com/auth/gmail.labels`, `https://www.googleapis.com/auth/gmail.readonly` |

## Run the tests

```sh
cargo nextest run -p emaigrator-connectors --test gmail_source
```

`FakeGmail` in `crates/testkit/src/gmail.rs` stands in for Google. It checks tokens and scopes, pages its lists, and can
let any request fail. The tests need no Google account, no database and no internet.

## Before Gmail is offered

A fake knows only what we know. Look at these with a real Google Workspace, and write the result into
[live-facts.md](../live-facts.md):

1. Create a service account, and allow it the one scope of the old mailbox in the Admin console.
2. Take a test mailbox with nested labels, a message with several labels, a draft, a chat, spam, and one message without a
   Message-ID.
3. On your branch, add Gmail to `providers()` and give it an arm in `ConnectionSpec::parse`. Then copy the mailbox twice.
   The second run must copy nothing.
4. Compare the answers of Google with those of the fake: labels, page sizes, and what a "slow down" looks like. Where they
   differ, change the fake and its test first.

Use made-up mail only. Never commit a key file, an address or an answer that holds one.
