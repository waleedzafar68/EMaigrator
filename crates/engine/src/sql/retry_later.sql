-- prepare retry_later(uuid, uuid, text, double precision)
-- $1 id, $2 token, $3 error code, $4 wait seconds. A mailbox is given up a day after the first failure in a row: one attempt can take
-- a second or an hour, so their number says nothing. With waits of 5 minutes the day ends before max_attempts.
update work
set state = case when attempt >= max_attempts or (kind = 'mailbox' and failing_since <= now() - interval '24 hours') then 'dead' else 'ready' end,
    failing_since = coalesce(failing_since, now()),
    run_at = now() + make_interval(secs => $4), last_error = $3,
    lease_token = null, lease_owner = null, lease_until = null
where id = $1 and lease_token = $2
returning state
