-- prepare write_refused(bigint)
-- $1 ledger id. Only at a destination that stores no key. It refused the last try, so nothing of that one is there: the row is as before `begin_write`. An older try can still have a copy.
update ledger set attempts = attempts - 1, dest_id = case when attempts > 1 then dest_id end, updated_at = now() where id = $1 and status = 'Writing'
