-- prepare folder_rows(bigint)
-- The messages that the source has in the folder. `first_path`: the folder that the key is made with.
select l.id, l.identity_key, l.occurrence, l.source_ref, l.message_id, l.size_bytes, l.message_date, l.subject, l.status, l.dest_id, l.attempts, f.source_path as first_path
from ledger l join folders f on f.id = l.folder_id
where l.folder_id = $1 and l.moved_to is null or l.moved_to = $1 order by l.id
