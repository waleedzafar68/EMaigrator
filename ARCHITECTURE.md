# EMaigrator: how a mailbox is copied

EMaigrator is one program and one PostgreSQL. The program serves the web page and the API, and it copies the mail. The
work queue is a table in the database. [DESIGN.md](DESIGN.md) says what EMaigrator promises and why.

- [The parts](#the-parts)
- [From a click to a copied mailbox](#from-a-click-to-a-copied-mailbox)
- [The work queue](#the-work-queue)
- [One mailbox, step by step](#one-mailbox-step-by-step)
- [What runs at the same time](#what-runs-at-the-same-time)
- [Limits of the providers](#limits-of-the-providers)
- [Errors and new tries](#errors-and-new-tries)
- [Stop, crash and restart](#stop-crash-and-restart)
- [Live progress](#live-progress)

## The parts

```
 browser ──► API and web page ──┐                        ┌──► old mailbox (read)
                                ├──► PostgreSQL ◄── engine
 command line ──────────────────┘    jobs, work, ledger  └──► new mailbox (write)
```

`emaigrator serve` runs all of it in one process. The commands `run`, `resume` and `reconcile` start the same engine for
one migration and end with it. More than one process can use one database: the queue gives each mailbox to one of them.

Everything that must survive a restart is in PostgreSQL. The server writes no file.

## From a click to a copied mailbox

1. **Check.** The engine reads the folders and message sizes of the old mailbox, compares them with the limits of the new
   provider and stores the plan.
2. **Approval.** The user picks a fix for each problem. One transaction sets the migration to Running and puts one item
   for each mailbox into the work queue.
3. **Copy.** The engine takes items from the queue and works on each mailbox as described below.
4. **End.** The transaction that finishes the last mailbox also ends the migration, deletes its passwords and puts the
   finish mail into the queue.

"Check and repair" starts at step 2 without a plan. It takes the proposed fix for each folder.

## The work queue

The table `work` holds three kinds of items: a mailbox, a check, and a finish mail.

- **Lane.** Only one item of a lane is worked on at a time. The lane of a mailbox is its new address, so two migrations
  never write into one mailbox at once.
- **Lease.** A worker takes an item for 60 seconds and renews that every 20 seconds. When no renewal has worked for 45
  seconds, it stops by itself. After 60 seconds another worker can take the item.
- **Fence.** Each transaction that writes results begins with the question whether the lease still holds. A worker that
  lost it writes nothing.
- **Pause and cancel.** The renewal also brings back what the user wants. So a pause works even when nothing else tells
  the worker.
- **Places.** Checks and mails have places of their own and never wait behind long mailboxes.

A signal of the database (`NOTIFY`) wakes the workers at once. It is only a doorbell: workers look every 2 seconds
without it, so a lost signal costs seconds and nothing else.

## One mailbox, step by step

1. **Claim.** Take the item, load the settings and open both mailboxes.
2. **List.** Read the folders of the old mailbox and decide the name of each in the new one. Then list the messages and
   write one row for each into the ledger, 1,000 at a time. A folder that the server refuses is noted, and the others go
   on.
3. **Find what is already there.** Read each folder of the new mailbox once. A message with our key is marked as
   migrated and is not copied. The other folders are searched too, because the user may have moved it.
4. **Copy.** For each open row: wait for memory, read the message, note in the ledger that a write begins, write it, note
   the result. The key goes onto the copy last. A copy with the key is therefore complete. IMAP and Gmail have no place for
   a key. As new mailboxes, which 0.2.0 does not offer, they are matched by Message-ID.
5. **Verify.** Count the old folder, and look up which of the copies the new mailbox still has. A copy that is missing
   makes the result "Needs your attention".
6. **Finish.** Store the result, and end the migration when it was the last mailbox.

A write that was interrupted is looked up before it is tried again. If a half message of ours is in Drafts, it is removed
first.

**Reconcile** takes the same steps. In step 4 it goes by the new mailbox as it is, and not by the ledger. It copies what
is missing there, and adds an attachment only when it is certain which message lacks it.

## What runs at the same time

| What | At once | Setting |
|---|---|---|
| Mailboxes | 8 | `engine.max_mailboxes` |
| Messages of one mailbox | 1 | `engine.copies_per_mailbox` |
| Memory for messages, for all mailboxes together | 512 MB | `engine.memory_budget_mb` |

A message takes three times its size out of the memory budget. When the budget is used up, the next message waits.

The order of the messages does not matter, because each copy keeps its own date. More speed comes from more mailboxes at
once. One mailbox is limited by the provider, not by the program.

## Limits of the providers

Each provider allows so many requests for each mailbox. A **pacer** in the program holds every request back until it fits.
Its numbers are in the part `[limits]` of the settings. IMAP servers name no such number. There the pacer limits only the
open sessions of a mailbox (`imap_connections`).

When a server still asks for a pause, only that mailbox waits, for as long as the server says, up to 24 hours. When it
names no time, the wait is 10 seconds, and doubles with each new refusal of the same request, up to one hour. After that
the pacer runs at half the speed, and each request that works makes it a little faster again.

The pacers live in the process. Two processes that read the same old mailbox do not know of each other.

## Errors and new tries

The class of an error decides, never its text:

| Class | Examples | What happens |
|---|---|---|
| Throttled | The server asks for a pause | Wait, then the same message again. This never fails a message |
| Transient | Timeout, an error inside the server | The same message after 5 seconds, 30 seconds and 2 minutes. Then its row is Failed |
| Unavailable | No connection, the key service is away | The whole mailbox waits and is tried again, for up to 24 hours without any success |
| Rejected | The message is refused, or too large | Its row is Failed. The next run tries it again |
| Gone | The message was deleted in the meantime | Its row is Skipped |
| Fatal | Sign-in refused, no such mailbox, mailbox full | The mailbox is Failed |

One failure stays as small as it is: a message does not stop its folder, a folder that the old mailbox refuses does not stop
its mailbox, and a mailbox does not stop the others. One exception: a folder that the new mailbox refuses to make ends the
mailbox, and the results name the folder. When only the name is taken, by something that is no mail folder, the program goes
on with a folder that has `_` at the end of its name.

Only the runner tries again. The http clients do not, except for one new token after a refused one. A long listing goes on
by itself after a short failure, because it would otherwise begin anew.

## Stop, crash and restart

- **A normal stop** (`docker compose stop`, Ctrl+C) lets the message in progress end, gives every item back and takes at
  most 25 seconds for it.
- **After a crash** nobody renews the leases. A minute later the next worker takes the mailbox, finds what has arrived and
  goes on.
- **Database away:** the engine waits. After 10 minutes without a working round the process ends, so that Docker starts
  a new one.

## Live progress

The page listens to `/api/v1/events`, a stream of server-sent events. The first event is the whole state, and each later
one is a change. The stream compares the rows in the database with what it has told, so it is right after a lost signal
or a new connection. Any process can serve any migration.

A page that cannot connect asks for the state every 10 seconds until the stream is back.
