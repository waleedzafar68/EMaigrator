-- prepare unhold(uuid)
update work set state = 'ready', run_at = now(), failing_since = null where job_id = $1 and state = 'held'
