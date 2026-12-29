# Known limits of version 0.2.0

What EMaigrator 0.2.0 does not do, or not always well, and what you can do about it. If you come from 0.1.0, read
[Upgrading](UPGRADING.md#from-v010) instead: it says what to do with the old installation.

**Find your case:**

| What you see | Points |
|---|---|
| A message is there twice | 9, 11, 12, 17 |
| A message or a folder is missing | 4, 5, 13, 16, 17, 22, 23 |
| A folder in the new mailbox has `_` at the end of its name, for example `Calendar_` | 5, at its end |
| Mail of other people was copied too | 5 |
| A message that you deleted is back | 14 |
| The count at the end does not fit | 13, 15 |
| Copied messages look like drafts, or have a wrong date | 7, 8 |
| An incomplete message is in Drafts | 10 |
| The Answered mark, colour labels or keywords are missing | 3 |
| A part of a message is missing | [The text after point 17](#when-a-message-can-arrive-twice-or-be-missing) |
| Your own mail server is refused | 2 |
| The copy, or the check before it, takes very long | 18 |
| An old migration cannot run again | 27 |
| An account is locked for sign-in | 24 |
| The mail about the end of a run came twice or not at all | 25 |

**All points:**

- [What is not copied](#what-is-not-copied)
- [What nobody has measured yet](#what-nobody-has-measured-yet)
- [When a message can arrive twice or be missing](#when-a-message-can-arrive-twice-or-be-missing)
- [Large migrations](#large-migrations)
- [Signing in to EMaigrator, mail and log](#signing-in-to-emaigrator-mail-and-log)
- [Where each point comes from](#where-each-point-comes-from)
- [Not in version 0.2.0: IMAP and Gmail as new mailboxes](#not-in-version-020-imap-and-gmail-as-new-mailboxes)

## What is not copied

1. **Only one direction.** 0.2.0 copies from an IMAP server to Microsoft 365. Amazon WorkMail counts as an IMAP server.
   Gmail, and Microsoft 365 as the old mailbox, are not offered.
2. **Only two ways to sign in to mailboxes.** For IMAP it is the password or an app password of each mailbox, so a list of
   50 mailboxes needs 50 passwords. For Microsoft 365 it is an app that you register, with its client secret. A server
   that takes only a sign-in in the browser (OAuth) cannot be read. A mail server in your own network is refused until you
   name it in `deploy/.env`, for example `EMAIGRATOR_IMAP__ALLOWED_PRIVATE_HOSTS=mail.example.internal`. Use its name,
   because a private IP address is always refused. A port other than 993 or 143 needs `EMAIGRATOR_IMAP__ALLOWED_PORTS`.
3. **The Answered mark**, which shows that you replied to a message, is not copied to Microsoft 365. Read state and flag
   are. Keywords and colour labels of the old mail server are not copied.
4. **Very large messages, and signed or encrypted messages over about 3 MB.** An organization in Microsoft 365 takes
   messages up to 35 MB, unless its administrator has raised that, to 150 MB at most. Signed or encrypted messages over
   about 3 MB are not copied either: they would have to be sent in parts, and that breaks the signature. The same limit of
   about 3 MB holds for the text of a message without its attachments, and for a message whose structure is damaged. The
   check before the copy does not find signed or encrypted messages over about 3 MB. The results name each message that was
   not copied, so you can save it as a file.
5. **Folders that other people share with you**, or that belong to a group. They are not copied, and neither is the
   folder that holds them, for example `user`. When some of them have mail, the check before the copy says so and names
   the first three. If you need this mail, copy it in the old mailbox into a folder of your own, and start the check
   again. When a server says only after a first run that a folder is shared, later runs leave it out, and the results
   name it. Some servers cannot say which folders are shared. Then these are copied too. To leave them out, write their
   names into the field "Exclude folders". This works only before the first run. Later, start a new migration for the same
   mailboxes and exclude the folder there. Mail that has arrived is found and not copied again.

   **A folder can get another name.** The new mailbox can use the name of a folder for something else, for example
   `Calendar`, or it can hide its own folder of that name. Then the mail goes into a folder with `_` at the end of its
   name, here `Calendar_`. The results show the name without it. If the old mailbox has a folder `Calendar_` too, the
   mail of both is in this one folder.

## What nobody has measured yet

The tests of 0.2.0 use stand-ins for Amazon WorkMail and Microsoft 365, not the real services. So start with one test
mailbox, and look at the result in Outlook. [live-facts.md](live-facts.md) lists every open question.

6. **Amazon WorkMail.** EMaigrator was not tested with it.
7. **The date.** EMaigrator tells Microsoft 365 when a message was received. Whether Outlook shows this date everywhere was
   not checked with 0.2.0. A message for which the old server gives no readable date gets the date in its header, and
   without one the time of the copy.
8. **The draft mark.** In a test of 0.1.0 on 2026-06-09, Microsoft 365 kept every copied message marked as a draft, and we
   know no supported way to take that mark away. 0.2.0 imports in the same way. Open a few copied messages in your test
   mailbox and see how Outlook shows them.

## When a message can arrive twice or be missing

9. **A crash and a message without a Message-ID.** If the program is killed while it writes such a message, the message can
   arrive twice. Most mail has a Message-ID.
10. **A half message in Drafts.** If the program is killed at the wrong moment, or if Microsoft 365 refuses its last step
    again and again, one incomplete message can stay in the Drafts folder of the new mailbox. The
    complete one is in its folder, or the next run copies it. You can delete the one in Drafts.
11. **Two migrations at the same time into one mailbox** under two different addresses of it: do not run them. EMaigrator
    tells mailboxes apart by address, so both would write at once, and a message could arrive twice. One after the other
    is safe.
12. **Mail that you sort in the old mailbox between two runs** is copied again, into its new folder. The first copy stays.
    The same happens to all mail of a folder that you rename there. So sort your mail in the new mailbox, after the last
    run. The same can happen to a whole folder when the old mail server numbers it anew and reports other sizes, for
    example after the provider has moved the mailbox.
13. **Mail that you move in the old mailbox while a run ends** can be missed by the count at the end. Leave the old mailbox
    alone until the results are there.

    **A new message that shows late:** the check at the end does not wait. If Microsoft 365 shows a new message late, the
    results call it missing. Wait some minutes and use Run again before you use Check and repair.
14. **Mail that you deleted in the new mailbox** is copied again by a new migration or by "Check and repair".
15. **Two old mailboxes into one new mailbox:** a message that both hold in the same folder arrives once. The results of the
    second one count it as already there.
16. **Two different messages with the same Message-ID** are rare, for example a mail that came directly and through a mailing
    list. The second one can be missing in two cases:
    - You make a second migration for the same mailbox, and the second message came after the first migration. Run the
      first migration again to copy it. That works for 90 days (point 27).
    - The first message has left its folder in the old mailbox, and the second one, with the same size too, has come into
      this folder. The next run takes it for the first one that has come back. Copy it by hand.
17. **"Check and repair" of copies that another program made** goes by Message-ID, date and files. When two messages look too
    much alike, it changes nothing and asks you to compare them. In rare cases it takes one for the other, and then a
    message is missing or there twice.

**When the old mail server is damaged:** the program copies what the old server gives. When a damaged server gives only a
part of a message, the program does not notice. A message that the old server gives with 0 bytes counts as failed in every
run, with the text that the mail server did not answer correctly. There is nothing in it to copy. Delete it in the old
mailbox, or leave it.

## Large migrations

18. **Speed and waits.** Microsoft 365 takes about 150 MB in 5 minutes for one mailbox. That is about 1.3 GB of mail an hour, so 50 GB
    take more than a day. Up to 8 mailboxes run at the same time. When a server asks the program to slow down and names no
    time, the mailbox waits 10 seconds, then twice as long each time, up to one hour. The page shows until when. It does
    not show this during the check before the copy: there only the log names a wait of more than a minute.
19. **10,000 mailboxes** fit into one migration. Make several for more.
20. **Many passwords on the command line.** Linux starts no program with a variable over 131,072 bytes. The list of passwords
    in `EMAIGRATOR_SECRET_FROM` reaches that at about 2,500 mailboxes. Make several migrations, or use the web page.
21. **Very many problems in one plan.** An approval with more than about 20,000 choices is refused. Split the migration.
22. **Very large folders.** A folder with more than about a million messages is left out, and the results name it.
23. **Servers that keep every folder below INBOX.** If you exclude `INBOX` there, you exclude all mail, because an entry
    takes the folders below it too. Exclude the single folders.

## Signing in to EMaigrator, mail and log

24. **A locked account.** Someone who controls ten or more networks can keep an account locked for sign-in. People who are
    signed in stay signed in.
25. **The mail at the end of a run** can come twice when the program stops at that moment. When the mail server refuses it
    for about 90 minutes, it does not come. Nor does it when an admin has removed the person who made the migration. The
    results are always on the page.
26. **Search in the log.** With a PostgreSQL of your own whose locale is `C`, letters such as Ä are found only in the same
    case. Choose a UTF-8 locale when you create the database.
27. **After 90 days.** The program deletes its records of the messages 90 days after the last run. Then you cannot run this
    migration again. Start a new one: it finds the copies that are there. `EMAIGRATOR_RETENTION__LEDGER_DAYS` changes the
    number.

## Where each point comes from

For people who work on the code. When you lift a limit, take its point out here.

<details>
<summary>Tests and places in the code</summary>

| Point | Test or place |
|---|---|
| 1, 2 | `providers_offer_only_the_lead_path`, `g84_only_the_operator_can_open_more` |
| 3 | `graph_new_4_flag_and_categories_arrive` |
| 4 | `destination_limits` in `crates/core/src/limits.rs`, `LARGEST_IMPORT` in `crates/connectors/src/graph/write.rs`, `bytes_and_shapes` |
| 5 | `folders_of_others_are_named_in_the_plan_and_stay_where_they_are`, `a_copied_folder_that_is_shared_now_is_left_out_by_name`, `a_search_folder_is_not_a_folder`, `a_hidden_folder_never_takes_the_mail_of_one_that_people_see` |
| 6, 7, 8 | The open rows of `docs/live-facts.md`: 00.3, M1 and M2 |
| 9 | `possible_duplicate` in `crates/engine/src/metrics.rs` |
| 10 | `lost_draft` in `crates/connectors/src/graph/write.rs`, `a_users_own_draft_is_never_deleted` |
| 11 | The lane in `crates/engine/src/sql/enqueue_run.sql` |
| 12 | `without_ids_that_stay_a_moved_message_is_copied_again`, the head of `crates/engine/src/runner/reconcile.rs` |
| 13 | `crates/engine/src/runner/verify.rs` |
| 14, 15 | `a_second_job_for_the_same_mailbox_copies_nothing_twice`, `two_mailboxes_may_go_into_one` |
| 16 | `Numbers` in `crates/engine/src/ledger.rs`, `a_new_message_can_count_for_one_that_left` |
| 17 | The tests `limit_…` in `crates/engine/tests/reconcile.rs`, and the head of `crates/engine/src/runner/reconcile.rs` |
| 18 | `[limits]` and `[engine]` in `deploy/emaigrator.example.toml`, `GRAPH_BYTES_PER_SECOND` in `crates/core/src/preflight.rs`, `retry_wait` in `crates/engine/src/runner/mod.rs` |
| 19 | `MOST_PAIRS` in `crates/server/src/pairs_csv.rs` |
| 20 | `source_secrets` in `crates/emaigrator/src/prompt.rs` |
| 21 | `BODY_LIMIT` in `crates/server/src/router.rs` |
| 22 | `Limits::line` in `crates/connectors/src/imap/mod.rs` |
| 23 | `in_scope` in `crates/core/src/folder.rs` |
| 24 | `fifty_failures_lock_the_account_for_every_address` |
| 25 | The head of `crates/engine/src/runner/email.rs` |
| 26 | `crates/engine/src/sql/audit.sql` |
| 27 | `crates/engine/src/sql/old_ledgers.sql` |

</details>

## Not in version 0.2.0: IMAP and Gmail as new mailboxes

With 0.2.0 you do not need this part. The code that copies into an IMAP or a Gmail mailbox is in this repository, and it is
switched off: no page and no command offers it. These are its limits, for a later version. Point 16 holds there too.

### IMAP and Gmail destinations: the server cannot store which copy is ours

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

#### A message can be missing although it counts as copied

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

#### A message can be there twice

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

#### Messages to compare by hand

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

### Gmail destinations: Google limits what one account takes in a day

Google limits the upload into one mailbox. A mailbox of 5 GB can need about 10 days. You do not have to do anything. When the limit is reached, the
run waits and goes on by itself. When Google names no time, the program asks again after 10 seconds, and then waits twice as long each time, up to
one hour. So the wait can go on up to one hour after the limit has ended.

The number comes from two pages of Google. The [page on errors of the Gmail API](https://developers.google.com/workspace/gmail/api/guides/handle-errors)
says that the upload limit is the same as for IMAP. The [page on bandwidth](https://knowledge.workspace.google.com/admin/gmail/gmail-bandwidth-limits)
gives 500 MB a day for IMAP. We have not tested yet how strict Google is.

### Gmail destinations: labels and dates that change

- Gmail has no folder for archived mail. You find it in All Mail. Archived mail that had labels in the old mailbox also gets the label `Archive`.
- When Google refuses a message in Sent or Drafts, the program tries it again with the label `Sent Mail (imported)` or `Drafts (imported)`. Keep such
  a label when it has mail in it. When Google refuses the message again, the label can stay empty. You can delete an empty one.
- When Gmail changed the date or a label of a message, the message has still arrived, and you do not have to do anything. The results page counts
  these messages under "Copied, with a change", and the message log has a note at each one. Some notes can be missing: a new migration does not
  repeat them, and a later run that finds the copy after the connection broke may not know of the change. So a message without a note can also have
  another date or label.

### IMAP destinations: names of folders

- The check before the run says that `Foo` and `foo` become one folder. Many IMAP servers keep both, and then you get both.
- A name cannot hold the character with which the server separates the levels. An underscore takes its place: where that character is a dot,
  `Dr. Smith` becomes `Dr_ Smith`. The same happens to `*`, `%` and control characters when the folder is not there yet, because some servers refuse
  them.

### IMAP destinations: messages with NUL bytes

A few old messages hold bytes with the value zero. The IMAP standard does not allow them in a normal upload, and the program sends them as they are.
A server can refuse such a message, and then it is reported, or change these bytes.
