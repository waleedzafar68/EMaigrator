-- prepare retry_later(uuid, uuid, text, double precision)
-- $1 id, $2 token, $3 error code, $4 wait seconds
update work
set state = case when attempt >= max_attempts then 'dead' else 'ready' end,
    run_at = now() + make_interval(secs => $4), last_error = $3,
    lease_token = null, lease_owner = null, lease_until = null
where id = $1 and lease_token = $2
returning state
