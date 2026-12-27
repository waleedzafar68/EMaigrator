-- prepare unhold(uuid)
update work set state = 'ready', run_at = now(), attempt = 0, failing_since = null where job_id = $1 and state = 'held'
