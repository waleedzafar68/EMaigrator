# CLAUDE.md: EMaigrator

> Guide for contributors and AI assistants: the rules, and the patterns that are not obvious from one file. Keep it
> **lean** (under 300 lines). It points at the documents that own a fact and does not repeat them.

## What this is

EMaigrator copies mailboxes: non-destructive, idempotent, resumable. It is one Rust program with PostgreSQL beside it.
**Message bodies and attachments are never stored**: they go through memory from the old mailbox to the new one.
Version 0.2.0 copies from IMAP (also Amazon WorkMail, not tested with it) to Microsoft 365.

It ships **open-core**: this repository is the free program for your own server (Apache-2.0). Hosted-only concerns
live in a separate layer and must **not** land here (convention 8).

## Documents (read before working)

| Document | Owns |
|---|---|
| `DESIGN.md` | Promises, scope, data, security, stack, decisions |
| `ARCHITECTURE.md` | How a mailbox is copied: queue, leases, steps, limits, errors |
| `FRONTEND-DESIGN.md` | The look of the web page |
| `docs/CONTRIBUTING.md` | Set up, commands, the strict build, what CI runs |
| `docs/PEOPLE.md` | Invite and remove people, and the rights of an admin |
| `docs/UPGRADING.md` | Back up, upgrade, go back, from v0.1.0. Its commands are tested |
| `docs/KNOWN-ISSUES.md` | What the current version does not do, or not well |
| `docs/connectors/authoring-a-connector.md` | How to add a provider |
| `docs/connectors/microsoft-365.md` | The app that a user registers |
| `docs/live-facts.md` | What real mail servers answered, and what is still open |

## Conventions that are not negotiable

1. **Tests first**: red, green, clean up, commit. Small changes.
2. **Verify before "done"**: run the command that proves it, and read its output.
3. **The safety tests cannot be skipped.** No stored body, no foreign tenant, nothing private in the log. Never replace one
   with a cheaper check, and never weaken a test to make a command pass.
4. **A contract changes together with everything that uses it**: the wire types (`web/src/api/types.ts`), the event stream,
   the error codes, the SQL and the signatures between crates.
5. **Layers.** `core` depends on no other crate of the workspace and on no crate that does I/O. `connectors` knows only
   `core`. The test `crates/core/tests/layers.rs` holds the whole list.
6. **No body in the database.** `MessageMeta` has no field for one. `crates/engine/tests/no_body.rs` and
   `crates/emaigrator/tests/whole_path.rs` search every column for the text of a test message. The scan
   (`crates/testkit/src/scan.rs`) reads the list of columns from the database, so a new table is searched by itself.
7. **Same parts for everybody.** Everything that the engine needs has an open-source container that a user can start. No
   service of one cloud, and no dependency with a commercial licence.
8. **Open-core boundary.** Hosted-only: billing and plan limits, organizations with several workspaces, branded sign-in.
   Tenant separation by row belongs here. Help from a model is a local one that the administrator runs, optional and off
   by default. A hosted AI service never lands here.
9. **Commits**: Conventional Commits, one logical change in each.

## Patterns that save time

- **One place builds the program.** `build()` in `crates/emaigrator/src/build.rs` puts store, keys, connectors and engine
  together, for the server, the command line and the tests. Give a new part to it as an argument.
- **One list of providers.** `providers()` in `crates/connectors/src/provider.rs` is what the API, the web page and the
  command line offer. Code for a direction can be there and switched off.
- **The tenant is an argument.** A function of the store that touches a migration takes `Access` (`crates/core/src/who.rs`)
  and reads the job with it before a statement that takes only the id. The compiler does not check that.
  `Access::System` is for the engine itself and never for a request.
- **Settings** are types in `crates/core/src/settings.rs`. `crates/emaigrator/src/settings.rs` loads and checks them, and
  `deploy/emaigrator.example.toml` shows each one with its default. Change the three together.
- **SQL** is one file for each statement in `crates/engine/src/sql/`, and line 1 is its `prepare` comment. After a change:
  `cargo sqlx prepare --workspace`, and commit `.sqlx/`. A migration in `crates/engine/migrations/` that was released is
  never edited. Add a new one.
- **A transaction that writes results begins with `fence`.** One that also changes the job begins with `lock_job`, and
  `fence` comes second. Locks go in the order `jobs`, `work`, `mailboxes`, `folders`, `ledger`.
- **No query without an end.** A connection can go silent. A query of a worker goes through `Hold::db`, `in_lease` or
  `within` (`crates/engine/src/runner/`).
- **Errors.** A connector returns a class and a code (`MailError`). The class decides what happens. `ERROR_RULES` in
  `crates/core/src/catalog.rs` turns the code into words for people. A new code gets its rule in the same change. Text
  from a mail server is never shown or logged.
- **Identity.** `crates/core/src/identity.rs` makes the keys that say when two messages are one. They are stored for good:
  no byte of the input of a hash may change.
- **Secrets** are the plain text itself, sealed by `crates/engine/src/secrets.rs`. `Debug` of a secret or an address shows
  nothing. Keep it so.
- **Only the runner tries again.** No retry in an http client, and no retry layer in a connector, except inside a listing
  that costs too much to begin again.
- **Web page.** Components reach the API only through the typed functions in `web/src/api/`, never with `fetch`. After a
  change of a route or a wire type run `scripts/openapi.sh`, and commit `openapi.json` and `web/src/api/generated.ts`.
  A step of the wizard takes the migration from the shell with `useWizard()` and does not load it again.
- **The program holds the web page.** `npm run build` comes before `cargo build`, or the page is an old one or missing.

## Commands

`docs/CONTRIBUTING.md` has all of them, with what they need. The ones for every day:

```sh
cargo fmt --all --check
CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --locked
cargo nextest run --workspace --locked
npm --prefix web run lint
npm --prefix web run test -- --run
sh scripts/tests/docs.sh
```

The Rust tests need `TEST_DATABASE_URL`, a PostgreSQL 16 or later in which they may create databases.

## Where things are

```
/crates   core, connectors, engine, server, emaigrator (the program), testkit (fake mail servers)
/web      the web page: Vite, React, TypeScript
/deploy   Dockerfile, compose file, example settings
/scripts  setup, release, checks, and their tests in scripts/tests
/docs     for users and contributors
```
