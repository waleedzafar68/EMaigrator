-- prepare folder_rows(bigint)
select id, identity_key, occurrence, source_ref, message_id, size_bytes, message_date, subject, status, dest_id, attempts from ledger where folder_id = $1 order by id
