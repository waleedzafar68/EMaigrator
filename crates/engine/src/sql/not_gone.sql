-- prepare not_gone(bigint, int, text)
-- $1 ledger id, $2 run, $3 error code. The copy took the message for deleted, but the source still lists it and does not give it.
update ledger set status = 'Failed', error_code = $3, run_no = $2, updated_at = now()
where id = $1 and status = 'Skipped' and error_code = 'engine:source-gone'
