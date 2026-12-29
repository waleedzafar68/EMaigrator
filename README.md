# EMaigrator

<!-- Out with the release of 0.2.0. -->
**Version 0.2.0 is not released yet.** This page describes it, and the commands of the quickstart work from the day of its
release on. To try it before that, [build it from source](#build-it-from-source). The last release,
[v0.1.0](https://github.com/waleedzafar68/EMaigrator/tree/v0.1.0), gets no fixes any more: if you run it, read
[From v0.1.0](docs/UPGRADING.md#from-v010).

**EMaigrator copies mailboxes to Microsoft 365**, from Amazon WorkMail or from any other server with IMAP. You run it
on your own computer or server, in the browser or on the command line. The old mailbox is only read, never changed.

EMaigrator copies mail and folders. It does not copy calendars, contacts, tasks, rules or settings.

This repository is the free program, licensed under [Apache-2.0](LICENSE).

**What to know before you start:**

- Version 0.2.0 copies to Microsoft 365 only. Gmail and other destinations are not part of it.
- Its tests use stand-ins for Amazon WorkMail and Microsoft 365, not the real services. WorkMail is read over IMAP, like
  every other server.
- Copied messages may stay marked as drafts. Microsoft 365 did that in a test of 0.1.0, and 0.2.0 imports in the same way.
- You need the password or an app password of each old mailbox, and an app that you register in Microsoft 365.
- Try it with one test mailbox first, look at the result in Outlook, and read the [known limits](docs/KNOWN-ISSUES.md).

## What it does with your mail

- **It only reads the old mailbox.** Nothing is deleted, moved or marked as read there.
- **It stores no mail.** Each message goes through memory from the old mailbox to the new one. The database keeps the
  facts about it: folder, date, size, Message-ID and the result. It keeps the subject only if you want the log to show it.
- **It goes on after a stop.** Each copy has a mark. A second run finds the mark and copies only what is missing. The
  rare case in which a message can arrive twice is in the [known limits](docs/KNOWN-ISSUES.md).
- **It checks first.** Before a copy it lists the folders and messages that Microsoft 365 can refuse, and proposes a
  fix for each. On the web page the copy starts only after you approve that plan.
- **It counts at the end.** The results compare the folders of both mailboxes and list every message that was not copied.
- **It repairs.** "Check and repair" compares a mailbox that already has mail with the old one, and copies what is
  missing. It starts at once, without a plan. On the command line this is `reconcile`.

## Quickstart

You need [Docker](https://docs.docker.com/get-started/get-docker/) with Compose 2.24 or later, and git.

**You have v0.1.0 on this computer?** Do not run these commands. Go to [From v0.1.0](docs/UPGRADING.md#from-v010).

**On Windows**, use this in place of the third command: `powershell -ExecutionPolicy Bypass -File scripts\setup.ps1`

```sh
git clone --branch v0.2.0 https://github.com/waleedzafar68/EMaigrator.git
cd EMaigrator
sh scripts/setup.sh
docker compose -f deploy/docker-compose.yml up -d --wait
```

`setup.sh` writes `deploy/.env` with a new password and a new key. Keep a copy of that file somewhere else: without the
key nobody can open the stored passwords.

Now make the first account:

```sh
docker compose -f deploy/docker-compose.yml logs emaigrator
```

It worked when the log has a line with `Setup link:`. Open the address after it and choose a password. You are the admin.
The link is good for 7 days. Without an account, each start writes a new link, and only the newest one works. The page
also takes the code after `#setup=`.

Then connect the mailboxes. For Microsoft 365 you register an app of your own first:
[how to connect Microsoft 365](docs/connectors/microsoft-365.md).

More than one mailbox? Connect one of them first. In step 5 on the page you list all of them, also the first one, by hand or
as a CSV file. The file has the columns `source_mailbox`, `destination_mailbox` and `source_password`.

**To let other people in,** or to make a second admin: [People](docs/PEOPLE.md).

**A port is in use?** Put another one into `deploy/.env`, for example `WEB_PORT=3001`. Run
`docker compose -f deploy/docker-compose.yml down`, then `docker compose -f deploy/docker-compose.yml up -d --wait`.

**It does not start?** `docker compose -f deploy/docker-compose.yml logs emaigrator` says why.

**To stop it:** `docker compose -f deploy/docker-compose.yml down`. The data stays.

**To back up or to get a new version:** [Upgrading](docs/UPGRADING.md).

## https and other computers

The page `http://localhost:3000` answers only on the computer that EMaigrator runs on. To open it from other computers,
give it a name with https. The name must lead to your server, and the ports 80 and 443 must be open. Then use this in
place of the third command of the quickstart:

```sh
sh scripts/setup.sh --domain mail.example.com
```

[Caddy](https://caddyserver.com/) then starts beside EMaigrator and gets the certificate. Is there a `deploy/.env`
already? Then the script changes nothing and prints the lines to add. On Windows the option is `-Domain`.

You have a proxy of your own? In `deploy/.env`, set `WEB_ORIGIN` to its https address, and `TRUSTED_PROXIES` to the
addresses from which it reaches EMaigrator. [`deploy/.env.example`](deploy/.env.example) explains every name.

## Documents

| Document | What is in it |
|---|---|
| [Connect Microsoft 365](docs/connectors/microsoft-365.md) | The app that you register, and its settings |
| [People](docs/PEOPLE.md) | Invite a person, make a second admin, remove a person |
| [Upgrading](docs/UPGRADING.md) | Back up, upgrade, go back, and the way from v0.1.0 |
| [Known limits](docs/KNOWN-ISSUES.md) | What 0.2.0 does not do, or not well |
| [Changelog](CHANGELOG.md) | What is new in each version |
| [Every setting](deploy/emaigrator.example.toml) | With its default. [`deploy/.env.example`](deploy/.env.example) has the names for Docker |
| [Design](DESIGN.md) and [Architecture](ARCHITECTURE.md) | Why it is built like this, and how a mailbox is copied |
| [Contributing](docs/CONTRIBUTING.md) and [a new connector](docs/connectors/authoring-a-connector.md) | For work on the code |
| [Security](SECURITY.md) | How to report a hole |

## On the command line

The same program works without the web page. Write what to copy into a file `profile.json`:

```json
{
  "from": {
    "provider": "imap",
    "auth": "ImapBasic",
    "settings": { "preset": "workmail", "region": "us-east-1", "accountEmail": "user@old.example.com" }
  },
  "to": {
    "provider": "graph",
    "auth": "GraphAppOAuth",
    "settings": {
      "tenantId": "00000000-0000-0000-0000-000000000000",
      "clientId": "00000000-0000-0000-0000-000000000000",
      "accountEmail": "user@new.example.com"
    }
  },
  "scope": {
    "pairs": [{ "sourceMailbox": "user@old.example.com", "destMailbox": "user@new.example.com" }]
  }
}
```

For another IMAP server, the `settings` of `from` are only `host` and `accountEmail`, for example
`{ "host": "imap.example.com", "accountEmail": "user@old.example.com" }`.

Then run it beside the stack of the quickstart. It asks for the password of the old mailbox and for the client secret of
the Microsoft 365 app:

```sh
docker compose -f deploy/docker-compose.yml run --rm --user "$(id -u)" -v "$PWD/profile.json:/profile.json:ro" -e EMAIGRATOR_SECRET_FROM -e EMAIGRATOR_SECRET_TO emaigrator run -p /profile.json
```

- To run it without a question, put the two secrets into `EMAIGRATOR_SECRET_FROM` and `EMAIGRATOR_SECRET_TO` before.
- `preflight` in place of `run` only looks for problems. `run --accept-fixes` takes every proposed fix.
- `run` prints the id of the migration. `status`, `resume`, `reconcile` and `report` take it with `--id`.

| Exit code | Meaning |
|---|---|
| 0 | Done |
| 2 | Wrong usage |
| 3 | No connection |
| 4 | Problems found before the copy |
| 5 | Failed |
| 6 | Done in part |
| 7 | Wrong settings or profile |
| 130 | Stopped |

There are also [downloads](https://github.com/waleedzafar68/EMaigrator/releases) for Linux, macOS and Windows. They need
a PostgreSQL 16 or later of your own.

## Build it from source

You need [Rust](https://rustup.rs/), a C compiler and Node 24. The web app comes first, because the program holds it.

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --release --locked -p emaigrator
```

The program is `target/release/emaigrator`. To start it you need a PostgreSQL 16 or later of your own, with an empty
database. Put its address, for example `postgres://user:password@localhost/emaigrator`, into `EMAIGRATOR_DATABASE__URL`,
and the output of `openssl rand -base64 32` into `EMAIGRATOR_SECRETS__MASTER_KEY`. Keep that key: without it nobody can
open the stored passwords. Then run `target/release/emaigrator serve`. It writes the `Setup link:` for the first account,
and the web page is at `http://localhost:8080`.

To work on the code, read [CONTRIBUTING](docs/CONTRIBUTING.md).

## What is free and what is hosted

This repository is the whole program for your own server. Hosted-only concerns (billing, plan limits, organizations with
several workspaces, branded sign-in) are not part of it. Tenant separation by row **is** part of it. Please keep
hosted-only features out of pull requests.

## License

[Apache License 2.0](LICENSE). See [`NOTICE`](NOTICE) for third-party attribution.

## Check a release

From version 0.2.0 on, the image and the downloads are signed by the workflow that built them. To check that, install
[cosign](https://docs.sigstore.dev/cosign/system_config/installation/) 3 and put your version in place of 0.2.0.

The image:

```bash
cosign verify waleedzafar68/emaigrator:0.2.0 \
  --certificate-identity https://github.com/waleedzafar68/EMaigrator/.github/workflows/release.yml@refs/tags/v0.2.0 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

A download, in the folder with the archive, `SHA256SUMS` and `SHA256SUMS.sigstore.json` from the release page:

```bash
cosign verify-blob SHA256SUMS --bundle SHA256SUMS.sigstore.json \
  --certificate-identity https://github.com/waleedzafar68/EMaigrator/.github/workflows/release.yml@refs/tags/v0.2.0 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
sha256sum --check --ignore-missing SHA256SUMS
```

The last command says `OK` for your archive. On macOS use `shasum -a 256` in place of `sha256sum`. On Windows, in
PowerShell, write the cosign command on one line without the `\`, and in place of the last command run this. It shows
the line of your file when the checksum is right, and nothing when it is wrong:

```powershell
Select-String (Get-FileHash emaigrator-0.2.0-x86_64-pc-windows-msvc.zip).Hash SHA256SUMS
```

The list of ingredients, `emaigrator-0.2.0.cdx.json`, has a signature of its own. Check it with the same cosign command
and these two names: `emaigrator-0.2.0.cdx.json` and `emaigrator-0.2.0.cdx.json.sigstore.json`.

- **macOS:** the program is not notarised by Apple, so macOS can block it when a browser downloaded it. After the check
  above, unpack the archive and allow the folder:
  `xattr -r -d com.apple.quarantine emaigrator-0.2.0-aarch64-apple-darwin`. On a Mac with an Intel processor the name
  has `x86_64` in place of `aarch64`.
- **If you scan the image:** the program holds a list of its crates. The list also names some that are not in the
  program, such as `ring`, `quinn` and `sqlx-mysql`. A finding about one of these is not about this image.
