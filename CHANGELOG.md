# Changelog

<!-- One line for each paragraph: GitHub shows every line break of a release text. -->

What changes for people who run EMaigrator. The newest version comes first.

## [0.2.0]

EMaigrator is written anew. It is now one program in one image, with PostgreSQL beside it.

**You run 0.1.0?** Nothing is taken over from it. Read [Upgrading](https://github.com/waleedzafar68/EMaigrator/blob/v0.2.0/docs/UPGRADING.md) before you start 0.2.0.

### What you get

- **One direction:** from Amazon WorkMail, or another IMAP server, to Microsoft 365. It copies mail and folders, and it only reads the old mailbox.
- **One image** for amd64 and arm64: `waleedzafar68/emaigrator:0.2.0`. It runs without root and has no shell.
- **The command line as a download** for Linux, macOS and Windows. It does the same work without the web page, and needs a PostgreSQL database too.
- **A check before the copy.** It lists the problems that it finds and proposes fixes. On the web page nothing is copied before you approve the plan.
- **Pause, resume, run again.** Reconcile compares with the new mailbox and copies what is missing there.
- **Results that you can keep:** the count of both mailboxes, a log of the messages, and a report as CSV or PDF.
- **Less stored data.** Stored passwords are encrypted and deleted at the end of a run. A button on the results page deletes the folder names, subjects and message ids too.
- **If you want it:** https with a certificate, the master key in Azure Key Vault, and help with errors from an AI model on your own computer.
- **Signed files.** The README says how to check the image and the downloads.

### What is gone

- **The three images.** The tags `api-*`, `workers-*` and `web-*` stay as they are and get no new version.
- **The message queue and the cache server.** PostgreSQL is the only other service.
- **The hub for live progress.** Programs read the event stream `/api/v1/events` in its place.
- **API tokens.** Every sign-in is a session with a cookie.
- **The old names of the settings.** `scripts/setup.sh` and `scripts/setup.ps1` write a new settings file.

## [0.1.0] - 2026-07-02

- The first public version, as three images with a message queue, a cache server and PostgreSQL.
- It copied from WorkMail and other IMAP servers to Microsoft 365, and had a connector for Gmail.
- A stopped run went on where it was, and Reconcile copied what was missing.
