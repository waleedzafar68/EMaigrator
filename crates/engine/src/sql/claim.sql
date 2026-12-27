-- prepare claim(uuid, text, double precision, uuid)
-- $1 token, $2 owner, $3 lease seconds, $4 only this job (or null). An expired lease of a paused job is claimable: read the wish first.
-- failing_since moves on by the time in which the item was due and nobody worked on it: the program was off, or its lane was taken.
-- Mail only for one job: a mail server that does not answer must not take the place of a mailbox.
with next as materialized (
    select w.id from work w
    where ((w.state = 'ready' and w.run_at <= now()) or (w.state = 'leased' and w.lease_until < now()))
      and w.attempt < w.max_attempts
      and (w.job_id = $4 or ($4::uuid is null and w.kind <> 'email'))
      and not exists (select 1 from work b where b.lane = w.lane and b.state = 'leased' and b.id <> w.id)
    order by w.priority, w.run_at
    for update skip locked limit 1
)
update work w
set state = 'leased', lease_token = $1, lease_owner = $2,
    lease_until = now() + make_interval(secs => $3), attempt = w.attempt + 1,
    failing_since = w.failing_since + (now() - case when w.state = 'leased' then w.lease_until else w.run_at end)
from next where w.id = next.id
returning w.id, w.kind, w.lane, w.job_id, w.mailbox_id, w.run_no, w.attempt, w.lease_token
