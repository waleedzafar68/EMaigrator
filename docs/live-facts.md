# Live facts

Answers that only a real mail server can give. Test mailboxes only.

A result is what the server answered, with its date. `open` means nobody has asked yet.
When something could not be measured, the result says why. No address outside `example.com`,
no tenant, organization, role or message id, and no company name: `scripts/live/facts-check.sh` enforces part of this.

The programs are in `scripts/live/`. Variable names are in `scripts/live/env.example`.

## 00.1 Access

| Id | Question | Method | Result | Date |
|---|---|---|---|---|
| A1 | Does the WorkMail test mailbox answer over IMAP? | `access A1`: LOGIN, EXAMINE INBOX. Waits for the WorkMail test mailbox | open | |
| A2 | Can the app open both Microsoft 365 test mailboxes? | `access A2`: token, then GET the inbox of each. Waits for the Microsoft 365 test tenant and app | open | |
| A3 | Is a mailbox outside the app's scope refused? | `access A3`: the same GET, expected 403 with a code, and in the same run 200 for `LIVE_GRAPH_ACCOUNT`. Waits for the Microsoft 365 test tenant and app | open | |
| A4 | Does the seed hold 10, 1, 1 and 0 messages in its four folders? | `seed --test-mailbox` once, then `access A4`: IMAP STATUS. Waits for the WorkMail test mailbox | open | |
| A5 | Do the WorkMail organization and the export bucket answer? | `access A5`: aws describe-organization and get-bucket-location. Waits for the organization and the bucket | open | |

## 00.2 Microsoft 365

| Id | Question | Method | Result | Date |
|---|---|---|---|---|
| M1 | Does the received date survive import, PATCH and move? | POST MIME, PATCH, GET, move, GET, then look in Outlook | open | |
| M2 | Does the message stay a draft? | Read isDraft after the move, without and with property 0x0E07 | open | |
| M3 | Is the id the same after the move? | Compare the ids of the POST, the move and a GET | open | |
| M4 | What does the beta importMime call keep, and which permission does it need? | importMime into a folder and sentitems, with and without the role | open | |
| M5 | What does a JSON create with date and draft properties give? | POST JSON with 0x0E06 and 0x0E07 | open | |
| M6 | Where is the size limit of a MIME import? | Base64 bodies of 4,000,000, 4,194,304 and 4,194,308 characters | open | |
| M7 | Where is the size switch for upload sessions? | Attachment POST of 2,999,999 bytes, sessions of three sizes | open | |
| M8 | Does one listing with expand return the migration key? | List 12 messages, 6 with a key | open | |
| M9 | How soon does a filter find a new message? | Ten imports, filters after 0 to 30 seconds | open | |
| M10 | How many requests at once before 429? | Eight GETs at the same moment | open | |
| M11 | Do upload parts count against the transfer limit? | Two attachments of 90,000,000 bytes within 5 minutes | open | |
| M12 | How fast is a one-by-one import? | 100 messages of 10 KB, median of each call | open | |
| M13 | Which folders are listed, and which names are refused? | Create a tree, list it, try reserved characters and lengths | open | |
| M14 | What status and code does each refusal give? | Wrong secret, wrong id, blocked mailbox, bad body, full mailbox | open | |
| M15 | Can creating a folder with an empty name prove the right to write? | The same POST with a writing and a reading app | open | |
| M16 | Does the published access recipe run as written? | By hand, from the owner's notes | open | |

## 00.3 WorkMail over IMAP

| Id | Question | Method | Result | Date |
|---|---|---|---|---|
| W1 | Which capabilities are offered before and after sign-in? | CAPABILITY, LOGIN, CAPABILITY | open | |
| W2 | Which separator and namespaces are there? | NAMESPACE and LIST | open | |
| W3 | What are the folder names, flags and roles? | LIST of all folders | open | |
| W4 | How is a non-ASCII folder name sent? | Raw name of the folder Grüße | open | |
| W5 | Can the library read the metadata of every seeded message? | UID FETCH of flags, date, size, envelope and structure | open | |
| W6 | Are the bytes the same as the bytes sent? | BODY.PEEK[] of all 12, SHA-256 | open | |
| W7 | Do reads leave the flags unchanged? | Flags before and after W5 and W6 | open | |
| W8 | How does a date search behave? | UID SEARCH with SINCE, BEFORE and ON | open | |
| W9 | How many sessions are allowed at once? | Open up to 20 sessions | open | |
| W10 | How fast is reading over one and two sessions? | Message 7 twenty times | open | |
| W11 | Does an idle session stay open, and is UIDVALIDITY stable? | NOOP after 11 minutes, two sessions | open | |
| W12 | What status and code does each refusal give? | Wrong password, unknown user, unknown folder | open | |

## 00.4 WorkMail with an impersonation role

| Id | Question | Method | Result | Date |
|---|---|---|---|---|
| E1 | Does the role token open the inbox, and how long does it live? | GetFolder, ExpiresIn | open | |
| E2 | Does a deep folder search return all mail folders? | FindFolder with Deep traversal | open | |
| E3 | Are item pages complete and without overlap? | FindItem in pages of 4 | open | |
| E4 | Does a date filter work? | FindItem by received date | open | |
| E5 | Is the MIME content the same as the bytes sent? | GetItem with MIME content, SHA-256 | open | |
| E6 | Do flags, draft mark and date come with the message? | GetItem with properties and two tags | open | |
| E7 | Are writes and other mailboxes refused? | CreateFolder, and GetFolder of the second mailbox | open | |
| E8 | Can a contact be read, with a stable id? | FindItem and GetItem in contacts, two sessions | open | |
| E9 | Can an event be read? | FindItem and GetItem in the calendar | open | |
| E10 | Does the token expire, and how fast are item reads? | Reuse after 16 minutes, 100 GetItem calls | open | |

## 00.5 WorkMail export file

| Id | Question | Method | Result | Date |
|---|---|---|---|---|
| X1 | Are folder names in the entry paths? | Paths of messages 1, 11 and 12 | open | |
| X2 | What pattern do the file names follow? | File names and extensions | open | |
| X3 | Are the bytes the same as the bytes sent? | SHA-256 of messages 1, 7, 9 and 10 | open | |
| X4 | Where are the flags? | Messages 1 and 2 | open | |
| X5 | Where is the received date? | Message 1 | open | |
| X6 | Are messages with the same or no Message-ID all there? | Messages 3, 4 and 5 | open | |
| X7 | What happens to the contact and the event? | List the other entries | open | |
| X8 | What does the log say about hash and counts? | sha384Hash and the total fields | open | |
| X9 | How big is the largest entry, and how well is it packed? | Sizes unpacked and packed | open | |

## 04.10 Recorded run

From an IMAP server to Microsoft 365, counted by `scripts/live/count.py`, which shares no code with the program.
R2 names the old mail server. When it is not Amazon WorkMail, this run says nothing about WorkMail.
The run is `crates/emaigrator/tests/live.rs`. Its mail is invented.

| Id | Question | Method | Result | Date |
|---|---|---|---|---|
| R1 | Which program ran, and when? | `emaigrator --version`, commit, date of the run | open | |
| R2 | Which mail server is the source, and what is in it? | Its name and version. `count.py source`: folders, messages, megabytes | open | |
| R3 | What is at the destination? | `count.py dest`: folders, messages | open | |
| R4 | Did everything arrive once? | `count.py compare`: missing and extra ids, folders without a partner. `status`: copied and failed messages | open | |
| R5 | Do 20 messages look the same on both sides? | By eye, Outlook on the web beside the old web client or the page of `count.py look`: how many were right, what differed | open | |
| R6 | Does a killed run end with the same numbers? | SIGKILL, then `resume`: messages done at the kill, messages after it, second copies | open | |
| R7 | What do later runs copy? | `resume` with nothing new, then `resume` after 5 new messages: copied messages of each | open | |
| R8 | Which import method was used, and what does a user see of the draft mark? | `standard` or beta. The list and an opened message in Outlook on the web | open | |
| R9 | Does a message of about 37 MB arrive? | A job of its own for the folder `large`: arrived, refused by Microsoft 365 or never accepted by the old server, the code, and the size limit of the mailbox | open | |
| R10 | Is the source unchanged? | `count.py source` before and after: counts and flags | open | |
| R11 | How fast was it? | Minutes, messages per minute, megabytes per minute, number of 429 answers | open | |
| R12 | What is left over at the destination? | `count.py dest`: messages in Drafts and in Deleted Items | open | |
| R13 | Does the connection test refuse an app that may only read? | `connect test --side to` with such an app: exit code and error code | open | |
| R14 | Does another tool count the same? | `Get-EXOMailboxFolderStatistics`: the count, and the reason for each difference | open | |

Folders have numbers in place of names. The three counts of a folder must be the same. One row can differ: the draft that the kill of step 6 left in Drafts, 0, 0, 1.

| Folder | Source count | `Migrated` rows of the report | Destination count |
|---|---|---|---|
