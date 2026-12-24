-- prepare unhold(uuid)
update work set state = 'ready', run_at = now() where job_id = $1 and state = 'held'
