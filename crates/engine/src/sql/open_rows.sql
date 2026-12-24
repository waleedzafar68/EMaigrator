-- prepare open_rows(uuid, bigint, bigint)
select id, identity_key, occurrence, source_ref, message_id, size_bytes, message_date, subject
from ledger where mailbox_id = $1 and folder_id = $2 and status in ('Pending','Writing') and id > $3 order by id limit 1000
