-- prepare fail_repair(bigint, int, text, text)
-- $1 ledger id, $2 run, $3 error code, $4 the copy, or null when nobody knows it. The next run finds the copy by it, also when the user has moved it.
-- In a row that was ever written `dest_id` would mean a draft, so only the draft of an open row stays.
update ledger set status = 'Failed', error_code = $3, run_no = $2, updated_at = now(),
    dest_id = case when attempts = 0 then $4 when status in ('Pending','Writing') then dest_id end
where id = $1 and status <> 'Skipped'
