-- prepare enqueue_preflight(uuid)
insert into work (id, kind, lane, job_id, run_no, priority, max_attempts)
select gen_random_uuid(), 'preflight', 'preflight:' || id, id, preflight_no, -10, 3 from jobs where id = $1
