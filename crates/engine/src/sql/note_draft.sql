-- prepare note_draft(bigint, text, text)
-- $1 ledger id, $2 destination id, $3 what is worth knowing once the message has arrived (or null)
update ledger set dest_id = $2, error_code = $3, updated_at = now() where id = $1 and status = 'Writing'
