-- prepare heartbeat(uuid, uuid, double precision)
-- $1 id, $2 token, $3 lease seconds. 0 rows: lease lost. The answer carries the job's pause or cancel wish.
update work w set lease_until = now() + make_interval(secs => $3) from jobs j
where w.id = $1 and w.lease_token = $2 and j.id = w.job_id returning j.desired_state
