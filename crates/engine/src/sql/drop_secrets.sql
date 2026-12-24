-- prepare drop_secrets(uuid)
-- $1 job. Same transaction as finish_job. A job that never ran has no use for a keep date: it cannot run again.
delete from credentials c using jobs j
where c.job_id = $1 and j.id = c.job_id and (j.keep_secrets_until is null or j.keep_secrets_until <= now() or j.run_no = 0)
