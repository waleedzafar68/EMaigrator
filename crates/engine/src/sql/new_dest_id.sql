-- prepare new_dest_id(bigint, text)
update ledger set dest_id = $2, updated_at = now() where id = $1 and status = 'Migrated'
