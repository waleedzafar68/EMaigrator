-- prepare rows_elsewhere(bigint, bigint[])
-- $1 folder, $2 the folders that go to the same destination folder. Rows of other folders with a Message-ID of this one: all of $2, because the entries there can be theirs, and of the rest those that hold an id. That can be a draft, or a copy whose repair failed.
-- `materialized`, and the mailbox as a value: else PostgreSQL can read the whole index once for each row of the folder.
with mine as materialized (select identity_key from ledger where folder_id = $1)
select l.id, l.identity_key, l.occurrence, l.source_ref, l.message_id, l.size_bytes, l.message_date, l.subject, l.status, l.dest_id, l.attempts, l.folder_id = any($2) as "is_merged!"
from ledger l
where l.mailbox_id = (select mailbox_id from folders where id = $1) and l.folder_id <> $1
  and (l.dest_id is not null or l.folder_id = any($2)) and l.identity_key in (select identity_key from mine)
