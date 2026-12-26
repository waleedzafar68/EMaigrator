-- prepare forget_verify(uuid, int)
-- $1 mailbox, $2 run. Numbers of another run, and those older than one hour. One row for each folder that lost its own.
update folders set source_count = null, dest_found = null, dest_missing = null, verified_run = null, verified_at = null
where mailbox_id = $1 and verified_run is not null and (verified_run = $2 and verified_at > now() - interval '1 hour') is not true
