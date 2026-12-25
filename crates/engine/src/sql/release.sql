-- prepare release(uuid, uuid)
-- $1 id, $2 token. Pause or shutdown. Uses no attempt. lease_until stays, here and in complete and free_lane: old_secrets asks when a job was last worked on. The job's wish decides the next state of a mailbox; a mail never waits for a resume.
with j as (select j.desired_state from jobs j join work w on w.job_id = j.id where w.id = $1 for share of j)
update work w
set state = case when w.kind = 'mailbox' and (select desired_state from j) = 'pause' then 'held' else 'ready' end,
    attempt = greatest(w.attempt - 1, 0), lease_token = null, lease_owner = null
where w.id = $1 and w.lease_token = $2
returning w.state
