-- prepare rows_of(bigint, text[])
select identity_key, occurrence, source_ref, size_bytes, coalesce(error_code = 'engine:source-gone', false) as gone
from ledger where folder_id = $1 and identity_key = any($2) order by identity_key, occurrence
