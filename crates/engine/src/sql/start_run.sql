-- prepare start_run(uuid, text, text[])
-- $1 job, $2 mode, $3 statuses it may start from. 0 rows: 409 INVALID_STATE. A job cancelled before its first run never got an approval.
update jobs set status = 'Running', mode = $2, desired_state = 'run', run_no = run_no + 1,
    started_at = now(), finished_at = null, error_code = null, version = version + 1
where id = $1 and status = any($3) and (status <> 'Cancelled' or run_no > 0) and data_deleted_at is null and exists (select 1 from mailboxes m where m.job_id = $1)
returning run_no
