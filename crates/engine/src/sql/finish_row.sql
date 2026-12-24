-- prepare finish_row(bigint, text, text, text, int)
-- $1 ledger id, $2 status, $3 destination id, $4 error code, $5 run. A done row never changes.
update ledger set status = $2, dest_id = coalesce($3, dest_id), error_code = $4, run_no = $5, updated_at = now()
where id = $1 and status not in ('Migrated','Skipped')
