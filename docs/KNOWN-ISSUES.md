# Known issues

Tracked, non-blocking defects with a known data-safety bound and a fix direction. Update or remove an
entry when it is fixed.

## RESOLVED 2026-06-09 — Graph MIME import + custom-folder resolution (`EMaigrator.Connectors.Graph`)

Two live-only defects (both shipped green because WireMock validates neither the body nor the live
`parentFolderId` shape) were root-caused against a live tenant and fixed; verified end-to-end by the gated
`GraphDestinationLiveTests`. Kept here for the non-obvious root causes:

1. **`UnableToDeserializePostBody` on every MIME write.** The folder-scoped endpoint
   `POST .../mailFolders/{id}/messages` **silently rejects** a `text/plain` base64-MIME body (it only
   deserializes a JSON `message` resource there — Graph's *JSON* error, distinct from the MIME path's
   `ErrorMimeContentInvalidBase64String`), despite the docs listing it as a MIME target. A raw `HttpClient`
   POST bypassing the SDK failed identically, exonerating Kiota and the MIME bytes. **Fix:** import MIME at
   the **top-level** `POST .../messages` (which Graph accepts → creates a draft in Drafts), then `move` it
   into the destination folder. Graph marks every MIME-imported message `isDraft=true` with no supported way
   to clear it after creation (confirmed live + by expert consensus), so we at least preserve source
   read/unread via the mutable `isRead` (a draft-flag mitigation via FTS export/reimport is a future option).

2. **Custom top-level folders never resolved.** Live Graph returns a top-level folder's `parentFolderId` as
   the mailbox root's **real id** (the literal `"msgfolderroot"` is only a URL alias) and never returns the
   root itself in the folder list, so `GraphFolderMapper` treated every custom folder as an orphan and
   dropped it. Well-known folders survived only via name aliases. **Fix:** `GraphMailFolderNode.BuildFromGraph`
   treats a parent that is absent from the complete fetched set as the root.

## Live Gmail→Exchange validation findings (2026-06-09) — tracked follow-ups

A full live reconcile (a test mailbox, Google Workspace → M365, ~650 labels, **320 messages copied,
0 write failures**) confirmed the write fix end-to-end and surfaced these. None block the write path:

- **Imported messages are drafts — ACCEPTED for v1.** Every MIME-imported message is `isDraft=true`
  (confirmed 200/200 in one folder); Graph offers no supported way to clear the flag after creation.
  Read/unread IS preserved (`isRead`). Decision: ship as-is. The FTS export→edit-flags→reimport workaround
  (Glen Scales) is the documented path if true non-draft fidelity is later required.
- **Gmail labels map to separate Exchange folders.** A message with multiple labels (e.g. `INBOX` +
  `IMPORTANT` + `CATEGORY_*`) is copied into EACH corresponding folder — the reconcile diffs per live-dest
  folder — so the same message lands in several folders. Expected given the label→folder mapping; revisit
  if single-folder placement is desired.
- **Reconcile is ~O(folders²) on the folder list.** Each folder scanned re-fetches the whole mailbox folder
  tree (`FetchFolderNodesAsync`), so a 650-folder mailbox issues ~650 full folder-list fetches. Correct but
  slow; cache the tree per reconcile run.
- **RESOLVED 2026-06-09 — Reconcile progress + job status now surface in the UI.** `ReconcileConsumer` now
  publishes a per-folder `MigrationProgressEvent` carrying a nested `ReconcileProgress`
  (foldersDone/folderTotal/copied/backfilled/skipped) so the reconcile Run view shows live folder-based
  progress, and a mode-agnostic `EfJobStatusFinalizer` rolls the parent `jobs.Status` to terminal once all
  its mailboxes are terminal (idempotent; gates on all-mailboxes-terminal so the resume-completion race
  below does not regress). Both migrate and reconcile publish a terminal `MigrationProgressEvent` so the
  SignalR `StatusChanged` fires once. The compose `api` service sets `Cors__AllowedOrigins__0`
  (`${WEB_ORIGIN:-http://localhost:3000}`) so a cross-origin SPA can negotiate the hub. (The ~O(folders²)
  folder-list re-fetch and EF Information-level command logging below remain open.)
- **EF command logging runs at Information in Production**, flooding worker logs with every SQL statement
  during a run; lower the `Microsoft.EntityFrameworkCore.Database.Command` category level.

## Reconcile progress is live-stream-only — cold loads start blind (`EMaigrator.Workers` + `EMaigrator.Api`)

**Severity:** low — UX only; no data impact. The per-folder `ReconcileProgress` exists only in the
SignalR stream: the server never persists running counts or completed-folder history (mailbox counts are
written once, at `SetTerminalAsync`). The SPA mitigates with a per-migration sessionStorage cache
(survives refresh in the same tab), but a NEW tab/browser/session shows "Scanning folders…" with no
counts and no folder history until the next live event — observed live: SENT/INBOX vanished from the
activity feed after a refresh onto a build that hadn't cached them. **Planned fix (agreed):**
`ReconcileConsumer` persists the running `ReconcileProgress` snapshot + completed-folder names per
mailbox (counts/folder names only — no body bytes; new columns must be allow-listed in the Infra
forbidden-column Theory), the REST progress payload serves it, and the SPA seeds from REST before the
stream connects. Additive CONTRACTS change. Do NOT deploy mid-run: rebuilding workers redelivers the
in-flight `ReconcileMailbox` and restarts the run (idempotent but resets a live test). Related cosmetic:
the reconcile Run view's Throughput tile always reads 0 (events publish `MsgPerMin=0`) — compute a
client-side rate or hide the tile in reconcile mode. Two further gaps from live re-run testing
(2026-06-10): **(a) reconcile ignores Pause/Cancel** — `ReconcileConsumer` never checks
`IMigrationControlGate`, so the Run view's controls have no effect on a reconcile (the migrate batch
path does check); **(b) reconcile writes no audit rows** — the reconcile copy path marks the ledger but
never writes `MigrationLogRow`s, so the Results audit table shows "No audit entries yet" for
reconcile-only jobs. (The re-run lifecycle defects — stale mailbox rows and unguarded double-start —
were fixed 2026-06-10: `POST /reconcile` now resets rows to Pending and 409s while Running.)

## Resume-completion race (`EMaigrator.Workers`)

**Severity:** low — misleading status only. **No data loss, no duplication.**

**Symptom.** A single `resume` of an already-finished migration can report `Completed` *before* the
re-seeded items finish.

**Mechanism.** `resume` reopens the migration to `Running` and re-publishes `StartMigration`, which
re-seeds `Pending` ledger rows. But `MigrationCompletionConsumer` writes the terminal status the instant
it observes `Pending == 0` (`counts.Pending == 0` → `SetTerminalAsync`). During a resume there is a
transient window where the completion consumer can observe `Pending == 0` (the re-seed has not landed
yet) and write a **premature terminal status**, driven by a lingering/redelivered
`MigrationProgressEvent`.

**Why it's safe.** Resume is idempotent: copies are gated by `ILedger.IsDoneAsync` (no re-copy) and
`SeedPendingAsync` never downgrades a done/failed row. `SetTerminalAsync` is itself idempotent. A
subsequent `resume` finishes any remaining work. So the only consequence is a temporarily misleading
status — never a lost or duplicated message.

**Do NOT "fix" by removing the seed-Pending-up-front design** — that design (seed all `Pending` before
publishing any folder, so `Pending` only ever decreases and `Pending == 0` unambiguously means complete)
is what eliminates the *original*, worse distributed-completion race. The proper fix belongs in the
engine: gate the completion consumer so it does not conclude terminal for a *reopened* migration until
its re-seed / fan-out-complete marker has run, or drain stale progress events on re-enqueue.

**Code sites:** `Consumers/MigrationCompletionConsumer.cs`, `Consumers/StartMigrationConsumer.cs`,
`Consumers/JobControlConsumer.cs`, `Persistence/EfMigrationStatusWriter.cs` (`SetTerminalAsync`).

## Retry policy has no delayed backoff (`EMaigrator.Workers`)

**Severity:** low — operational. Both transports use `UseMessageRetry(r => r.Immediate(DlqRetryCount))`
(`WorkerServiceRegistration.cs`), so on a provider `429` the batch retries **immediately** with no
`Retry-After` honored — the rate-limiter bucket penalty is the only pacing. The `429`'s `Retry-After` is
dropped because `WriteResult` (a frozen Core contract) has no field for it. Adding delayed/interval retry
(or the RabbitMQ delayed-message-exchange plugin) is a deferred follow-up that also needs a CONTRACTS
change to carry `Retry-After`. A maintainer tuning `DlqRetryCount` or diagnosing 429 storms needs this
context.

## Frontend live API/SignalR integration is not wired (Wave F)

**Severity:** expected — tracked work, not a defect. The SPA (`/web`) calls relative `/api/v1` +
`/hubs/migrations` with **no Vite dev proxy** and CSP `connect-src 'self'`; only `VITE_USE_MOCKS=1` makes
it run standalone. Going live (Wave F) requires deciding same-origin (reverse-proxy `/api` + `/hubs` to
the .NET API) vs cross-origin (then widen the `index.html` CSP `connect-src`, confirm cookie `SameSite`,
and revisit the hub's no-`accessTokenFactory` stance), plus the tracked items: usage-data wiring,
API-authoritative `canBatch`, cross-origin WS, per-row dashboard live updates.

## Run again: a new message can count as one that has left

Almost each mail has a Message-ID, a code that the first mail program gives to it. Two different messages can have the same one, for example a mail
that came to you directly and once more through a mailing list. When a message leaves a folder of the old mailbox, and another one with the same
Message-ID and the same size comes into this folder, the next run takes it for the first one that has come back. It does not copy it. This is rare,
but it can happen at each kind of destination, Microsoft 365 too.

## IMAP source: folders that other people share with you

They are not copied. When there is mail in them, the check before the run says so and names the first three. The folder that holds the shared folders,
for example `user`, is not copied either. If it has mail of yours, the check names it in the same way.

Some mail servers cannot say which folders are shared. Then these are copied too. To leave them out, write their names into the field "Exclude folders".

## IMAP and Gmail destinations: the server cannot store which copy is ours

In rare cases a message is missing although the program says that it was copied, and mail can be in the new mailbox twice. So keep the old mailbox
until you have checked the new one. To copy new mail later, use Run again on the same migration: a new one does not know what was copied, and can
copy it once more.

**Do not move mail in the new mailbox before the last run of this migration has ended.** This also holds when an earlier run was Completed, if you
want to run it again. It is best to move no mail in the old mailbox either.

A later run is Run again, or a second pass, on the same migration. A new migration is one that you set up once more for the same mailboxes. Check and
repair is the run that compares both mailboxes and copies what is missing.

A copy in such a mailbox shows only its Message-ID, a code that the first mail program gives to almost each message. So the program knows less there
than at a Microsoft 365 destination. A run takes a message in the folder for the copy when both the Message-ID and the received time are the same, to
the second. Check and repair is less strict: when only one message there has the Message-ID, it counts whatever its received time is. Only a message
whose writing was cut off needs the same received time here too.

Gmail does not show the received time. So at a Gmail destination the Message-ID alone decides, in a run too. The message that counts as the copy can
then be one that came days before or after.

An IMAP server gives each message of a folder a number. It can number a whole folder anew, for example after a repair of the server. You do not see
this in your mail program.

### A message can be missing although it counts as copied

Each case needs two different messages with one Message-ID. The table says when the case can happen.

| Case | IMAP | Gmail |
|---|---|---|
| Check and repair finds mail that is no copy. You put it there, or it came from another old mailbox or another migration. | With any received time | Yes |
| You moved the copy of the other message to the folder where this one still has to arrive, or another tool put one there. So move mail only after the last run. | With the same received time | Only in a new migration, after a break of the connection, or when another tool put it there |
| Another migration, or another old mailbox into the same account, brought the other message. That one can have left the old mailbox since then. | With the same received time | Yes |
| You deleted the copy, and then the server numbered the folder anew. One other message there has the Message-ID. | With any received time | No |
| The connection broke and the message did not arrive. Before the next try other mail with its Message-ID came into the new mailbox. | In the same folder, with the same received time | In any folder. It is enough that Google stores the other message late, and a limit of Google then stops this one for a moment |

At an IMAP server there are two more cases, both with the same received time:

- The connection breaks again and again while the one message is written, and later while the other one is. The server must also be one that does not
  tell the number of its next message.
- The connection breaks while a message is written, and then you move this message in the old mailbox. The copy in the folder where it was can count
  for the other message.

This last case can also happen at Gmail, with any received time.

When you delete one of two copies that look alike, a later run can name the wrong one of the two messages as missing.

An attachment can be missing too. A run compares no attachments, so a copy that another tool made without one counts as whole. Check and repair
reports it. At Gmail it cannot compare attachments, so it reports each message with attachments that this migration did not copy itself.

### A message can be there twice

A new migration:

- It copies again mail without a Message-ID, and mail that you moved to another folder in the old or the new mailbox. A folder that you renamed counts
  as another one.
- At an IMAP server it can also copy all sent mail again when the new mailbox has got another folder for sent mail since the first migration, for
  example `Sent Items` from a mail program.
- An IMAP server can store another received time than the one that the program gives it. Then a new migration copies the whole mailbox again.
- When Google shows new mail in a folder late, a new migration that starts in that time copies this mail again. The same happens to a message that
  Google cannot give at that moment.

Mail from somewhere else:

- A person or another tool made a copy before, and it has another received time. A run copies the mail again. At Gmail such a copy counts, and the mail
  is not copied again.
- Two old mailboxes go into one new one at an IMAP server, and both have the mail. It arrives twice when they got it at different seconds.

A later run, or Check and repair:

- You moved mail in the new mailbox. At an IMAP server a later run reports it as missing, and Check and repair copies it again.
- You moved mail in the old mailbox after it was copied. From an old IMAP mailbox the next run copies it again into its new folder. From Microsoft 365
  or Google only Check and repair does so, after the new server numbered the folder of the copy anew.

A break of the connection, or a refused message:

- When the connection breaks during a write, the program looks for the copy before it writes again. It cannot find it when the message has no
  Message-ID, or when the server stored another received time. Nor can it when the server numbered the folder anew during the run and cannot search
  for a Message-ID. In rare cases it also fails when another message with the same Message-ID was copied into the folder just before, or when
  Google stores the copy only after the program has looked.
- Google refused a message, and you copied it by hand under another label. A later run that can write it does not see your copy.

### Messages to compare by hand

When the program cannot tell which of two such messages is there, it does not copy the message. It lists it under "Messages to compare by hand"
(`engine:same-message-id`).

1. Use Run again once before you compare by hand. If this happened in a new migration, use it on the first migration of this mailbox: it knows which
   message is missing when it wrote the copies itself.
2. If the message is still in the list, find the messages with this Message-ID in both mailboxes.
3. Copy by hand what is missing.

After a break of the connection a message can be in this list although its copy is there. This also happens when you deleted or moved one of the two
messages in the old mailbox after a run in which it failed. When you find the copy in the new mailbox, there is nothing more to do.

A message can also stay in the list after you have copied it. At Gmail two messages that are both there can wait for each other for ever when you
moved or archived one of the copies. Then Run again and Check and repair do not help, only the comparison by hand.

## Gmail destinations: Google limits what one account takes in a day

Google limits the upload into one mailbox. A mailbox of 5 GB can need about 10 days. You do not have to do anything. When the limit is reached, the
run waits and goes on by itself. When Google names no time, the program asks again after 10 seconds, and then waits twice as long each time, up to
one hour. So the wait can go on up to one hour after the limit has ended.

The number comes from two pages of Google. The [page on errors of the Gmail API](https://developers.google.com/workspace/gmail/api/guides/handle-errors)
says that the upload limit is the same as for IMAP. The [page on bandwidth](https://knowledge.workspace.google.com/admin/gmail/gmail-bandwidth-limits)
gives 500 MB a day for IMAP. We have not tested yet how strict Google is.

## Gmail destinations: labels and dates that change

- Gmail has no folder for archived mail. You find it in All Mail. Archived mail that had labels in the old mailbox also gets the label `Archive`.
- When Google refuses a message in Sent or Drafts, the program tries it again with the label `Sent Mail (imported)` or `Drafts (imported)`. Keep such
  a label when it has mail in it. When Google refuses the message again, the label can stay empty. You can delete an empty one.
- When Gmail changed the date or a label of a message, the message has still arrived, and you do not have to do anything. The results page counts
  these messages under "Copied, with a change", and the message log has a note at each one. Some notes can be missing: a new migration does not
  repeat them, and a later run that finds the copy after the connection broke may not know of the change. So a message without a note can also have
  another date or label.

## IMAP destinations: names of folders

- The check before the run says that `Foo` and `foo` become one folder. Many IMAP servers keep both, and then you get both.
- A name cannot hold the character with which the server separates the levels. An underscore takes its place: where that character is a dot,
  `Dr. Smith` becomes `Dr_ Smith`. The same happens to `*`, `%` and control characters when the folder is not there yet, because some servers refuse
  them.

## IMAP destinations: messages with NUL bytes

A few old messages hold bytes with the value zero. The IMAP standard does not allow them in a normal upload, and the program sends them as they are.
A server can refuse such a message, and then it is reported, or change these bytes.
