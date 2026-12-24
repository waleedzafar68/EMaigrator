-- prepare reset_mailboxes(uuid)
-- $1 job. Same transaction as start_run.
update mailboxes set status = 'Pending', total = 0, migrated = 0, skipped = 0, failed = 0, msgs_per_min = 0, current_folder = null, throttled_until = null, error_code = null, started_at = null, finished_at = null
where job_id = $1
