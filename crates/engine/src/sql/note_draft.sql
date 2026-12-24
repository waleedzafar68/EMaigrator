-- prepare note_draft(bigint, text)
-- $1 ledger id, $2 destination id
update ledger set dest_id = $2, updated_at = now() where id = $1 and status = 'Writing'
