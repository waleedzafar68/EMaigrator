-- prepare open_rows(uuid, bigint, bigint)
-- The messages that the source has in the folder $2. `first_path`: the folder that the key is made with.
select l.id, l.identity_key, l.occurrence, l.source_ref, l.message_id, l.size_bytes, l.message_date, l.subject, f.source_path as first_path
from ledger l join folders f on f.id = l.folder_id
where l.mailbox_id = $1 and (l.folder_id = $2 and l.moved_to is null or l.moved_to = $2) and l.status in ('Pending','Writing') and l.id > $3 order by l.id limit 1000
