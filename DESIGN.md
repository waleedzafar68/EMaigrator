# EMaigrator: design

What EMaigrator is, what it promises, and why it is built like this. [ARCHITECTURE.md](ARCHITECTURE.md) tells how a
mailbox is copied, step by step. [FRONTEND-DESIGN.md](FRONTEND-DESIGN.md) owns the look of the web page.

- [What it does](#what-it-does)
- [For whom](#for-whom)
- [What is free and what is hosted](#what-is-free-and-what-is-hosted)
- [What version 0.2.0 copies](#what-version-020-copies)
- [One model in the middle](#one-model-in-the-middle)
- [Mail is never stored](#mail-is-never-stored)
- [A message arrives once](#a-message-arrives-once)
- [Problems are found before the copy](#problems-are-found-before-the-copy)
- [Data and how long it stays](#data-and-how-long-it-stays)
- [Security](#security)
- [The web page and the command line](#the-web-page-and-the-command-line)
- [Watching it run](#watching-it-run)
- [The repository](#the-repository)
- [Tests](#tests)
- [Decisions](#decisions)

## What it does

EMaigrator copies a mailbox from one provider to another: folders, messages, read state, flags, dates
and categories (when the old mailbox gives them; an IMAP server does not).
Three promises hold everywhere:

1. **The old mailbox is only read.** Nothing is deleted, moved or marked there.
2. **No mail is stored.** A message goes through memory from one server to the other.
3. **A run can stop at any moment and go on later.** What has arrived is found and not copied again.

It copies mail only. Calendars, contacts, tasks, rules and settings are not copied.

## For whom

| Person | Scale | What they need |
|---|---|---|
| An IT person who moves a company or a customer | Up to thousands of mailboxes | A list of mailbox pairs, filters, a report for each mailbox |
| One person with one mailbox | Once | A straight path, plain words, and no need to watch it |

Both use the same pages. The short path is the normal one. A list of mailboxes is a choice, and dates, folders and the
log are in a part of the page that is closed at first.

The people whose mail is moved do not use EMaigrator. They give a password or a consent at most.

## What is free and what is hosted

This repository is the whole program for your own server, under Apache-2.0. A hosted service may be built on top of it,
in a repository of its own.

| In this repository | Only in the hosted layer |
|---|---|
| The engine: every connector, the check before the copy, the ledger, the work queue | Billing and plan limits |
| The command line, the web page and the API | Organizations with several workspaces, and customer administration |
| Accounts: one or more tenants in one database, separated by row | Sign-in with Google or Microsoft through an app of the service |
| Help with unknown error codes from a local model | Running and scaling the service |

The help of a model is optional and off by default. It asks a local model that the administrator runs. A hosted AI
service is never part of this repository.

Billing belongs to the hosted repo.

## What version 0.2.0 copies

| Connector | As the old mailbox | As the new mailbox |
|---|---|---|
| IMAP, also Amazon WorkMail | Yes | Not in 0.2.0 |
| Microsoft 365, through Microsoft Graph | Not in 0.2.0 | Yes |
| Gmail, through the Gmail API | Not in 0.2.0 | Not in 0.2.0 |

WorkMail has no API for mail, so it is read over IMAP like every other server. It was not tested with Amazon WorkMail.
[AWS ends WorkMail on 2027-03-31](https://docs.aws.amazon.com/workmail/latest/adminguide/workmail-end-of-support.html),
and that is why this way comes first.

`providers()` in `crates/connectors/src/provider.rs` is the one list of what a user can choose. Code for a direction that
is not in that list may be in the repository. No page and no command offers it.

## One model in the middle

Each migration goes old mailbox → one common model → new mailbox. A connector knows one provider and nothing about the
others. A new provider is one new connector, not one for every pair.

A connector uses the provider's own API where there is one, and IMAP where there is none. The API gives better answers
about limits, and it knows things that IMAP does not, such as categories.

## Mail is never stored

A worker reads one message into memory, writes it to the new mailbox and forgets it. There is no table, no file and no
queue that could hold a body or an attachment. `MessageMeta`, the type that the engine keeps, has no field for one, and
a test looks through every column of the database for the text of a test message.

## A message arrives once

The **ledger** is a table with one row for each message that was listed. It is the only record of what is done.

- **Identity key:** the Message-ID. A message without one gets a hash over sender, recipient, subject, date and the
  decoded text. Never over the raw bytes, because servers rewrite them on the way.
- **Migration key:** a hash of the identity key and the old folder. It is written on the copy in the new mailbox, as the
  last step, so a copy with this key is complete. Another run, also of another migration, finds it there.
- **Reconcile** ("Check and repair" on the web page) compares with the live new mailbox and not with the ledger. It also
  knows copies of other tools by their Message-ID. It copies what is missing and adds a missing attachment only when it
  is certain. In every other case it changes nothing and names the message.

There is one known gap: a message without a Message-ID can arrive twice when the program is killed at the wrong moment.
See [the known limits](docs/KNOWN-ISSUES.md).

## Problems are found before the copy

**The check.** Before the first write, EMaigrator reads the folders and the sizes of the messages, and compares them with
the limits of the new provider. The result is a plan: each problem, and a proposed fix. Examples are a folder name with a
forbidden character, a folder that is too deep, or a message that is too large. On the web page a copy starts only after
the user approves the plan. The command line stops with exit code 4, unless it runs with `--accept-fixes`. "Check and
repair" has no plan: it starts at once and takes the proposed fix for each folder.

**Errors during the copy.** The class of an error decides what happens, never its text:

| What happens | What EMaigrator does |
|---|---|
| The server asks for a pause | Waits as long as it says, or longer each time when it names no time, and goes on more slowly |
| A connection breaks | Tries again, by itself |
| One message is refused | Notes it and goes on. The results list it, and the next run tries it again |
| The sign-in is refused, or the new mailbox is full | Ends this mailbox and says why. The others go on |

**The catalogue.** `ERROR_RULES` in `crates/core/src/catalog.rs` turns an error code into a cause and an advice in plain
words. It is a fixed list, so it works without the internet and has tests. A pull request with a new rule is welcome. The
raw text of a server is never shown.

For a code without a rule of its own, the page can ask a local model when the administrator has set one up. Only the code
is sent. The answer is shown as a guess, and nothing is done with it.

## Data and how long it stays

PostgreSQL is the only place with data. The tables are in `crates/engine/migrations/`.

| Data | How long |
|---|---|
| Bodies and attachments | Never stored |
| Passwords and client secrets, encrypted | Until the run ends, or until a day that the user chooses, 14 days at most. In a migration that nobody goes on with: 30 days |
| Subjects, only when the user wants them in the log | 30 days (`retention.log_days`) |
| Ledger: folders, dates, sizes, Message-IDs, results | 90 days after the run (`retention.ledger_days`), or until the user deletes it |
| Mailbox addresses, server names and totals of a migration | Stay, also after Delete my data |
| Accounts and sessions | A session ends after 60 minutes without use, and after 12 hours in any case |

There is no filter that searches subjects for names. It would miss some. A switch that is off keeps its promise.

Every migration belongs to a tenant. A function of the store that reads or changes a migration takes `Access`: one tenant,
or the system itself. Most SQL statements take only the id of the migration. So the function first reads the migration with
`Access`, and answers `NotFound` for one of another tenant. The compiler does not check this. The test
`another_tenants_id_is_404_on_every_route` does, for every route with an id.

## Security

**Stored passwords.** Each password is sealed with a data key of its own (AES-256-GCM). The data key is locked by the
master key. The master key is either local (`secrets.master_key`, 32 bytes) or an RSA key in Azure Key Vault
(`secrets.mode = "AzureKeyVault"`), which never leaves the vault. Whoever has only the database cannot read a password.
The sealed text names the key that locked it. A key that is missing or away never deletes a password by itself: the work
waits for up to a day. Then the run ends, and its passwords are deleted as after every run.

This is not a zero-knowledge design. Whoever runs the server can open the passwords, because the program has to sign in
while nobody is there.

**Access to the mailboxes.** For IMAP it is a password or an app password. For Microsoft 365 the user registers an app of
their own. EMaigrator has no shared app, so no third party gets access to the mail.

**Access to EMaigrator.** Accounts with a password (argon2id) and a session in a cookie. The database holds only hashes of
session tokens and codes. The first account needs the setup link from the log, and it is an admin. Everybody else needs
an invite link from an admin, see [People](docs/PEOPLE.md). Sign-in has limits for each address and each account.

**The network.** The compose file opens the web page on this computer only. A public address (`public_url`) with `http` and
any other host name is refused, unless `allow_insecure_http` is on. A mail server that a user names must have a public address, unless
the administrator allows it in `imap.allowed_private_hosts`. The answer to a refused name shows whether that name exists
in the inner network.

## The web page and the command line

Both do the same work with the same engine. The web page is a React app that the program holds inside its own file, so
page and API always fit together and have one address. Progress arrives as an event stream.

| Step of the web page | What happens there |
|---|---|
| Task | Copy, or "Check and repair" |
| Providers | The old and the new one |
| Source, then Destination | The settings and the password or client secret of each side. A test must pass before the check starts |
| What to copy | One mailbox or a list, also from a CSV file. Dates, folders and the log if wanted |
| Review | The plan with its problems and fixes, and the approval. "Check and repair" leaves this step out |
| Run | Progress of each mailbox, pause, resume and cancel. The page can be closed |
| Results, after the last step | The count of both mailboxes, the log, what was not copied and why, and a report as CSV or PDF |

## Watching it run

- **Logs** go to standard error, as text or as JSON.
- **Metrics** are on a page for Prometheus when `telemetry.metrics_listen` is set: copied messages, failed messages,
  pauses that a server asked for, and possible duplicates.
- **Traces** go out as OTLP over HTTP when `telemetry.otlp_endpoint` is set.
- **`/health`** says whether the program and its database work.

No log line holds a mail address, a password or a subject.

## The repository

```
crates/core         the common model, keys, limits, plan, error catalogue. No network, no database
crates/connectors   IMAP, Microsoft Graph, Gmail, and the pacer for their limits
crates/engine       database, work queue, runner, secrets, retention
crates/server       API, sessions, event stream, reports, and the web page
crates/emaigrator   the program: settings, command line, and the one place that puts everything together
crates/testkit      fake mail servers for the tests
web                 the web page (Vite, React 19, TypeScript, Tailwind)
deploy              Dockerfile, compose file, example settings
scripts             setup, checks and release
```

`core` depends on no other crate of the workspace and on nothing that does I/O. `connectors` knows only `core`. A test
over the output of `cargo metadata` keeps it so.

| Layer | Choice |
|---|---|
| Program | Rust, one file. axum for http, tokio, rustls |
| Database | PostgreSQL 16 or later, through sqlx. Every statement is checked against the schema when it is compiled |
| Web page | Vite, React 19, TypeScript, Tailwind, Radix |
| Image | Distroless, without a shell and without root |

## Tests

| What | How |
|---|---|
| Keys, names, plan, catalogue | Unit tests |
| Queue, ledger, runner, API | Against a real PostgreSQL. Each test has a database of its own |
| Connectors | Against fake servers in `crates/testkit` that answer like IMAP, Graph and Gmail |
| Web page | Vitest, and Playwright against the real program with fake mail servers |
| Real servers | By hand, with test mailboxes only. [`docs/live-facts.md`](docs/live-facts.md) has the results, and says what is still open |

## Decisions

| Decision | Why |
|---|---|
| One common model in the middle | A new provider is one connector, not one for every pair |
| The provider's API first, IMAP where there is none | Better answers about limits, and more of the message arrives |
| The user registers an app of their own | No shared app that could reach every customer's mail, and no review by the providers to wait for |
| Never store a message | It is the promise that can be checked, and there is nothing to steal or to delete |
| A key on the copy, not only a table | A new migration, or one after a lost database, still knows what has arrived |
| The work queue is a table in PostgreSQL | One service less to run. Work, ledger and status change in one transaction |
| One program in one image | Nothing to put together, and no versions that do not fit |
| The user approves the plan | No folder is renamed without a yes, and nobody has to watch the run |
| A fixed error catalogue first, a model only on request | It can be tested, works offline, and never acts by itself |
| Subjects off by default | A switch is honest. A filter for names is not |
| Passwords go when the run ends | They are keys to live mailboxes, not a record |
| An event stream, not a socket | It is a plain http answer, and the server needs no second protocol for it |
