-- prepare reopen_row(bigint, int)
-- $1 ledger id, $2 run. Reconcile only: the live destination lost the message. An open row stays as it is: it may know its draft.
update ledger set status = 'Pending', dest_id = null, error_code = null, run_no = $2, updated_at = now()
where id = $1 and status not in ('Pending','Writing')
