# How to write a connector

A connector reads mail from one provider, writes mail to it, or both. You write a module in `crates/connectors/src/`, name
it in a few lists, and test it against a fake server. The part that runs the copy, `crates/engine`, needs only the two
changes of [step 8](#4-the-places-to-change).

Read these three first: `imap/`, `graph/` (Microsoft 365) and `gmail/`. Each of them is a source and a destination. Not
every direction is offered to users yet. `providers()` says which, see [the places to change](#4-the-places-to-change).

## 1. What you implement

All traits are in `crates/core/src/connector.rs`. The comment at each function is its contract.

| Trait | What it is | Functions |
|---|---|---|
| `MailSource` | One open old mailbox. It never changes that mailbox | `caps`, `list_folders`, `list_messages`, `open`. `list_refs` has a default |
| `MailDestination` | One open new mailbox | `list_folders`, `ensure_folder`, `write`, `list_entries`, `add_attachments`. These have a default: `stores_key`, `is_renumbered`, `list_ids`, `attachments_of` |

`SourceCaps` says what your source can do, for example whether it knows flags or a received date. Say `false` when in
doubt: the plan then warns the user, and nothing is promised that does not arrive.

The engine gets both from a `ConnectorFactory` (`crates/connectors/src/factory.rs`). There is one, `Connectors` in
`shipped.rs`, and it has a third function, `probe`: the test of a connection. A probe signs in and counts folders and
messages. For a destination it also proves the right to write. It changes nothing, with one exception: IMAP has no question
for that right, so a probe of an IMAP destination makes the folder `EMaigrator test`, puts one message into it and deletes
the folder.

## 2. Rules that every connector keeps

**Mail**

- **No body is stored.** `MessageMeta` has no field for one. `list_messages` gives details only, and `open` gives the bytes
  of one message, in memory. A listing reads a body only to build the key of a message without a Message-ID.
- **Every source gives a message the same key.** Take the Message-ID with `IdentityKey::from_message_id`, and the content
  with `content_key` when there is none (`crates/connectors/src/content_key.rs`). A key of your own would copy mail twice.
- **A failed command is never an empty result.** An `Err` ends the stream, and the folder is read again. One bad message is
  a `ListItem::Unreadable`, and the stream goes on.
- **`Gone` only when the server says that the message is not there.** It is then skipped, as if its owner had deleted it.

**Writing**

- **`Ok` only when the message is complete and in its folder.** Put the migration key on the message as the last step
  before it moves there. What has no key is not finished.
- **A server without a place for the key**, such as IMAP or Gmail: answer `false` in `stores_key`. The engine then goes by
  the Message-ID, and `WriteRequest::taken` names the copies that belong to other messages. Never answer with one of them.
  `Rejected` then says that nothing of the message has arrived.
- **`Attempt::Repeat` looks first.** An answer can be lost after the message arrived. Search the folder for the key, and give
  `AlreadyThere` when it is found. Report the id of a half-written message with `WriteJournal::draft_created`, so that a
  repeat can finish or remove it.
- **Say it when the copy differs**, for example in its date or a label: `WriteJournal::note` with a code. The results count
  these messages.
- **`ensure_folder` gives the same folder when it is asked twice.** Paths of folders are unique in one mailbox. Replace the
  character U+0000 in names, because PostgreSQL stores none.

**Errors**

- **The class alone decides what happens next.** `Throttled` waits, `Transient` tries the message again, `Unavailable` tries
  the mailbox again, `Rejected` gives up one message, `Gone` skips it, `Fatal` stops the mailbox.
- **The code is `provider:detail` or `provider:status:detail`**, for example `graph:429`. Take the detail from a list that you
  know, or from one plain word of the server. Never pass on its text: that can hold an address or a password.
- **Do not repeat a request in the connector.** The engine does, and it keeps count. Two exceptions: one new token after a
  401, and a long listing that would otherwise begin anew (`Waits` in `patience.rs`).

**Servers and secrets**

- **Every request goes through the `Pacer` of the mailbox** (`pacer.rs`). It keeps the limits of the provider, and after a
  "slow down" it halves its speed. Tell it with `throttled`. IMAP servers name no such limit. There the pacer limits only
  the open sessions of a mailbox (`imap_connections`).
- **A host that a user types is checked by `resolve`** in `hostguard.rs` before anything connects to it. Connect to the
  addresses that it returns, never to the name.
- **A fixed address of a provider belongs into `BaseUrls`**, which only tests change. HTTP goes through `Http` in `http.rs`,
  and it follows no redirect. A large body goes through `Http::upload`, which gives a slow line the time that it needs.
- **Ask for the smallest right that works**, for each side on its own. A token lives in memory only.
- **No secret in `Debug`, in the log or in an error.** Secrets are `SecretString`.

## 3. The settings and the secret

A connection has a sign-in method, settings and one secret. `ConnectionSpec::parse` in `spec.rs` is the only place that
reads the settings. It gives all wrong fields back at once, and an unknown key is an error. The web page and the command
line both use it.

| Provider | Settings | Secret |
|---|---|---|
| IMAP, other server | `preset` (`custom`), `host`, `port`, `security` (`implicit` or `starttls`), `accountEmail` | The password |
| Amazon WorkMail | `preset` (`workmail`), `region`, `accountEmail` | The password |
| Microsoft 365 | `tenantId`, `clientId`, `accountEmail` | The client secret, its value and not its id |

`accountEmail` may be left out. `port` and `security` have defaults: TLS from the first byte on port 993, or port 143 when
`security` is `starttls`. The secret is the plain text itself, not JSON around it. Gmail will take the whole text of the
key file of a service account. A setting never holds a secret: settings are stored as they are, secrets are stored
encrypted.

## 4. The places to change

1. `crates/core/src/who.rs`: your provider in `ProviderId`, and its sign-in method in `AuthMethod`.
2. `crates/core/src/limits.rs`: what folder names, paths and message sizes your destination accepts. The plan shows a
   problem before the copy.
3. `crates/core/src/catalog.rs`: a rule in `ERROR_RULES` for each error code, with a cause and an advice in plain words.
4. `crates/connectors/src/spec.rs`: the settings of your provider.
5. `crates/connectors/src/shipped.rs`: `source`, `destination` and `probe`.
6. `crates/connectors/src/provider.rs`: `providers()` says what the product offers. The API, the command line and the web page
   show nothing else. Your provider comes into this list last. For the trial copy between real mailboxes add it on your
   branch, because the program refuses a provider that is not in the list. Merge the entry only after that copy worked.
7. `web/src/wizard/StepConnect.tsx`: the fields of the connection. `web/src/components/ProviderRoute.tsx`: the name.
   `crates/emaigrator/src/prompt.rs`: how the command line asks for the secret, when it is more than one line.
8. `crates/engine`: a new file in `migrations/` that adds your provider and its sign-in method to the CHECK constraints of
   `jobs` and `connections`, and an arm in `keeps_secret()` in `src/secrets.rs`. Without that arm each edit of the
   connection drops the saved secret.
9. Places that the compiler does not name: `one_secret_per_mailbox` in `crates/core/src/who.rs`, `messages_per_minute` in
   `crates/core/src/preflight.rs`, `REFUSED_BY` and `SECRETS` in `web/src/routes/RunAgain.tsx`.
10. The speed and the addresses: `Rates` in `crates/connectors/src/pacer.rs` with its number in `LimitSettings`
    (`crates/core/src/settings.rs`), `BaseUrls` in `crates/connectors/src/factory.rs`, and the allowed hosts in `http.rs`
    beside it.

The compiler names the places in Rust where a `match` over the providers has no answer yet. It does not name
`ConnectionSpec::parse`: its last arm refuses every provider that has none, so change it by hand. After a change of the
wire types run `scripts/openapi.sh`, see [CONTRIBUTING](../CONTRIBUTING.md#the-checks).

## 5. Tests

Tests replace the server, not the connector. `crates/testkit` holds the fakes `FakeImap`, `FakeGraph` and `FakeGmail`. They
speak the protocol on a local port, and count what is asked of them. `Fault` lets a request fail: a status, a lost
connection, a slow answer, or a change that happens while its answer is lost. `message()` builds a mail.

Write a fake for your provider, and tests in `crates/connectors/tests/` for at least these cases:

- Every message is listed once, in its folder, and a change during the listing loses none.
- A message with and without a Message-ID gets the same key as from IMAP.
- Each known answer of the server has its code and its class, and none of its text reaches the code or the log.
- A lost answer at each step of a write leaves one complete message after the repeat.
- A throttle holds back the mailbox, and the wait of the server is kept.

```sh
cargo nextest run -p emaigrator-connectors
```

These tests need no database and no internet. A fake shows what you believe about a provider. So write down what a real
account showed in [live-facts.md](../live-facts.md), and what is still open.
