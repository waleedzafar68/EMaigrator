# Contributing to EMaigrator

Thank you for helping. This page says how to set up, which commands to run, and which rules a change must keep.

By taking part you agree to our [Code of Conduct](../CODE_OF_CONDUCT.md). Contributions are accepted under the
[Apache-2.0 license](../LICENSE) of the project.

- [Ways to help](#ways-to-help)
- [Set up](#set-up)
- [Run it while you work](#run-it-while-you-work)
- [The checks](#the-checks)
- [Rules for a change](#rules-for-a-change)
- [Dependencies](#dependencies)
- [A new version](#a-new-version)

## Ways to help

- **A bug or an idea:** open an [issue](https://github.com/waleedzafar68/EMaigrator/issues). There are templates.
- **A security hole:** never in a public issue. See [SECURITY.md](../SECURITY.md).
- **A new error rule:** `ERROR_RULES` in `crates/core/src/catalog.rs` turns an error code into a cause and an advice. A
  good first change.
- **A new provider:** see [how to write a connector](connectors/authoring-a-connector.md).
- **Not here:** hosted-only concerns, which are billing and plan limits, organizations with several workspaces, and
  branded sign-in. They belong to a separate layer.

## Set up

You need:

- [Rust](https://rustup.rs/) through `rustup`. It installs the version in `rust-toolchain.toml` by itself.
- A C compiler: Xcode command line tools, `build-essential`, or the C++ build tools of Visual Studio.
- Node 24, for the web page.
- PostgreSQL 16 or later for the tests, one that holds nothing you need. With Docker:

```sh
docker run -d --name emaigrator-tests -e POSTGRES_PASSWORD=postgres -p 127.0.0.1:5432:5432 postgres:17
```

Get the code and build it. The web page comes first, because the program holds it:

```sh
git clone https://github.com/waleedzafar68/EMaigrator.git
cd EMaigrator
npm --prefix web ci
npm --prefix web run build
cargo build --locked
```

The tests need one variable and [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/):

```sh
export TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/postgres
cargo nextest run --workspace --locked
```

There are about 1,500 tests. The first run compiles for several minutes, and the tests then take about 12 minutes on a
laptop. Each test that needs a database makes its own, `em_t_…`, and a later run deletes those that are older than an
hour. So the server needs several GB of free space. To run a part, name it: `cargo nextest run -p emaigrator-core`.

## Run it while you work

Make a database, then start the program. Keep the same key as long as you keep the database, or the stored passwords
cannot be opened any more:

```sh
psql postgres://postgres:postgres@localhost:5432/postgres -c 'create database emaigrator_dev'
export EMAIGRATOR_DATABASE__URL=postgres://postgres:postgres@localhost:5432/emaigrator_dev
export EMAIGRATOR_SECRETS__MASTER_KEY=$(openssl rand -base64 32)
cargo run -p emaigrator -- serve
```

It answers on `http://localhost:8080` and writes the setup link for the first account to the terminal. To work on the web
page, start this in a second terminal. It shows each change at once on `http://localhost:5173` and sends the calls of
the API to the program:

```sh
npm --prefix web run dev
```

To see a whole copy without real mailboxes, use the fake mail servers: `web/e2e` does so in a browser, and
`crates/emaigrator/tests/whole_path.rs` without one.

## The checks

CI runs all of these for every pull request. Run those that your change can break.

| Command | What it checks |
|---|---|
| `cargo fmt --all --check` | The format |
| `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --locked` | The lints. A warning is an error |
| `cargo nextest run --workspace --locked` | The tests |
| `scripts/findings-check.sh` | That no test for a known fault was lost. Names such as `g76_…` belong to that list |
| `npm --prefix web run lint` | The lints of the web page |
| `npm --prefix web run build` | Its types, and the build |
| `npm --prefix web run scan:bundle` | That the build holds no key or password |
| `npm --prefix web run test -- --run` | Its unit tests |
| `sh scripts/tests/docs.sh` | That the documents fit the program |
| `sh scripts/tests/cutover.sh` | That nothing of the old program is left |
| `shellcheck scripts/*.sh scripts/tests/*.sh` | The shell scripts |
| `python3 -m unittest discover -s scripts/live/tests` | The scripts of the live runs |

CI also searches the history for keys with gitleaks, and refuses a file in `plans/`.

These need more than a normal set-up:

- **The browser tests** start the real program with fake mail servers. They need `TEST_DATABASE_URL`, and once
  `npx playwright install chromium` in `web/`:

  ```sh
  npm --prefix web run build
  cargo build -p emaigrator --bins --example e2e_server --locked
  npm --prefix web run e2e
  ```

- **The SQL checks** need `psql`, `cargo install sqlx-cli --version 0.9.1 --locked --no-default-features --features postgres`
  and an empty database:

  ```sh
  psql postgres://postgres:postgres@localhost:5432/postgres -c 'create database emaigrator_sql'
  export DATABASE_URL=postgres://postgres:postgres@localhost:5432/emaigrator_sql
  scripts/contract-sql.sh
  cargo sqlx prepare --workspace --check
  ```

  Then run `unset DATABASE_URL`, or later builds go on asking that database. After a change of a statement leave out
  `--check`, and commit `.sqlx/`.

- **The wire types.** After a change of a route or its data run `scripts/openapi.sh`, and commit `openapi.json` and
  `web/src/api/generated.ts`.
- **The image** is tested by `scripts/tests/image.sh`, `scripts/tests/compose.sh` and `scripts/tests/setup.sh`, and the
  scripts of a release by `scripts/tests/release.sh`. Each says in its first lines what it needs.

## Rules for a change

1. Fork the repository, make a branch from `main`, and open a pull request against `main`.
2. **Write the test first**, and see it fail. Then make it pass.
3. Use [Conventional Commits](https://www.conventionalcommits.org/) (`fix:`, `feat:`, `docs:`, `refactor:`, `test:`,
   `chore:`, `ci:`), with one logical change in each.
4. **Fix the code, do not weaken the gate.** Never change or skip a test, or switch off a lint, only to make a command
   pass.
5. **The safety tests cannot be skipped:** no stored body, no data of another tenant, nothing private in the log.
6. **Change a contract together with everything that uses it:** the API and its types, the event stream, the error codes,
   the settings and their example file.
7. **The layers stay.** `core` depends on no other crate of the workspace and on no crate that does I/O. The test
   `crates/core/tests/layers.rs` has the whole list.
8. **The tenant is a required argument.** A function of the store that reads or changes a migration takes `Access`, and
   reads the job with it before a statement that takes only the id.
9. **One place puts the program together:** `build()` in `crates/emaigrator/src/build.rs`, with plain arguments. One list
   says what is offered: `providers()` in `crates/connectors/src/provider.rs`.
10. **The web page reaches the API only through the typed functions** in `web/src/api/`.

[CLAUDE.md](../CLAUDE.md) has the patterns that save time, for people and for AI assistants.

## Dependencies

- Versions that more than one crate uses are in `[workspace.dependencies]` of `Cargo.toml`. `Cargo.lock` is committed, and
  every command runs with `--locked`.
- Only licences on the list in `deny.toml` are allowed, and never a commercial one. Check with
  `cargo deny --all-features --locked check bans licenses sources`.
- After a change of a dependency run `sh scripts/licences.sh`. It writes `THIRD-PARTY-LICENSES`, which travels with the
  program. Its first lines say what it needs.
- Known holes in dependencies are looked for in a job of their own, once a week and for each pull request. A new report
  does not stop your build.
- A service that the engine needs must have an open-source container that everybody can start.

## A new version

Change the version in `Cargo.toml` only in the commit that gets the tag. `scripts/setup.sh` writes this number into
`deploy/.env`, so a number without an image would break the quickstart of everybody who takes `main`.
