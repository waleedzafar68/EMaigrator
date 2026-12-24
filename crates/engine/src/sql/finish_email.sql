-- prepare finish_email(uuid, int, text)
-- $1 job, $2 run, $3 status. Same transaction as finish_job. The key stops a second mail for one run.
with e as (insert into job_emails (job_id, run_no, status) values ($1, $2, $3) on conflict do nothing returning job_id, run_no)
insert into work (id, kind, lane, job_id, run_no, max_attempts, priority)
select gen_random_uuid(), 'email', 'email:' || job_id || ':' || run_no, job_id, run_no, 20, -10 from e
