# Changelog

<!-- One line for each paragraph: GitHub shows every line break of a release text. -->

What changes for people who run EMaigrator. The newest version comes first.

## [0.2.0]

EMaigrator is written anew. It is now one program in one image, with PostgreSQL beside it.

**You run 0.1.0?** Nothing is taken over from it. Read [Upgrading](https://github.com/waleedzafar68/EMaigrator/blob/v0.2.0/docs/UPGRADING.md) before you start 0.2.0.

### What you get

- **One direction:** from Amazon WorkMail, or another IMAP server, to Microsoft 365. It copies mail and folders, and it only reads the old mailbox.
- **One image** for amd64 and arm64: `waleedzafar68/emaigrator:0.2.0`. It runs without root and has no shell.
- **The command line as a download** for Linux, macOS and Windows. It checks, copies, resumes and reconciles without the web page, and needs a PostgreSQL database too.
- **A check before the copy.** It lists the problems that it finds and proposes fixes. On the web page a new copy starts only after you approve the plan. "Check and repair" makes no plan and starts at once.
- **Only your own folders.** Folders that other people share with you stay where they are when the old mail server says that they are shared. The check names those that hold mail.
- **Pause, resume, run again.** Reconcile compares with the new mailbox and copies what is missing there.
- **Waits without your help.** When a mail server asks for a pause, only that mailbox waits, and it goes on by itself. When the server names no time, each wait is longer than the last one, up to one hour.
- **Results:** the count of both mailboxes, a log of the messages for 90 days, and a report as CSV or PDF that you can save.
- **Less stored data.** Stored passwords are encrypted. They are deleted when the run ends, or on a later day that you choose, 14 days at most. A button on the results page deletes the folder names, subjects and message ids too.
- **People:** an admin invites colleagues, makes another admin, and removes a person. Whoever is removed is signed out at once, and their migrations go on.
- **If you want it:** https with a certificate, the master key in Azure Key Vault, and help with errors from an AI model on your own computer.
- **Signed files.** The README says how to check the image and the downloads.

### What is gone

- **Gmail and Microsoft 365 as the old mailbox.** This version copies only from Amazon WorkMail or another IMAP server, and only to Microsoft 365.
- **The three images.** Version 0.1.0 is withdrawn. Do not use its images any more: the tags `api-*`, `workers-*` and `web-*`.
- **The message queue and the cache server.** PostgreSQL is the only other service. With https, Caddy runs beside it.
- **The hub for live progress.** Programs read the event stream `/api/v1/events` in its place.
- **API tokens.** Every sign-in is a session with a cookie.
- **The old names of the settings.** Move your old `deploy/.env` away and keep it. Then `scripts/setup.sh` or `scripts/setup.ps1` writes a new one.

## [0.1.0] - 2026-07-02, withdrawn

**Withdrawn on 2026-12-29.** Do not start it any more. If you run it, read [Upgrading](https://github.com/waleedzafar68/EMaigrator/blob/v0.2.0/docs/UPGRADING.md#from-v010).

- The first public version, as three images with a message queue, a cache server and PostgreSQL.
- It copied from WorkMail and other IMAP servers to Microsoft 365, and had a connector for Gmail.
- A stopped run went on where it was, and Reconcile copied what was missing.
