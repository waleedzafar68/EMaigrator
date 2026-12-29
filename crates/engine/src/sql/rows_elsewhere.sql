-- prepare rows_elsewhere(bigint, bigint[])
-- $1 folder, $2 the folders that go to the same destination folder. Rows of other folders with a Message-ID of this one: the entries there can be theirs, and an id that they hold is taken. That can be a draft, or a copy whose repair failed. And the messages of $2 that could not be read: they can have any Message-ID.
-- A message that moved counts for the folder where it is now. `first_path`: the folder that the key is made with. `lies_here`: its copy was written with a folder of $2, wherever the message is now.
-- `materialized`, and the mailbox as a value: else PostgreSQL can read the whole index once for each row of the folder.
with mine as materialized (
    select identity_key from ledger where folder_id = $1 and moved_to is null or moved_to = $1
    union all
    select identity_key from ledger where folder_id = any($2) and identity_key like 'ref:%'
)
select l.id, l.identity_key, l.occurrence, l.source_ref, l.message_id, l.size_bytes, l.message_date, l.subject, l.status, l.dest_id, l.attempts,
       f.source_path as first_path, coalesce(l.moved_to, l.folder_id) = any($2) as "is_merged!", coalesce(l.copied_to, l.folder_id) = any($2) as "lies_here!"
from ledger l join folders f on f.id = l.folder_id
where l.mailbox_id = (select mailbox_id from folders where id = $1) and coalesce(l.moved_to, l.folder_id) <> $1
  and l.identity_key in (select identity_key from mine)
