-- prepare claim_small(uuid, text, double precision, boolean)
-- $1 token, $2 owner, $3 lease seconds, $4 also mail. Scans and mail only, so they never wait behind long mailboxes. Scans first: a person waits for them, and many mails can wait for one mail server.
with next as materialized (
    select w.id from work w
    where ((w.state = 'ready' and w.run_at <= now()) or (w.state = 'leased' and w.lease_until < now()))
      and w.attempt < w.max_attempts and w.kind <> 'mailbox' and (w.kind <> 'email' or $4)
      and not exists (select 1 from work b where b.lane = w.lane and b.state = 'leased' and b.id <> w.id)
    order by w.kind = 'email', w.priority, w.run_at
    for update skip locked limit 1
)
update work w
set state = 'leased', lease_token = $1, lease_owner = $2,
    lease_until = now() + make_interval(secs => $3), attempt = w.attempt + 1
from next where w.id = next.id
returning w.id, w.kind, w.lane, w.job_id, w.mailbox_id, w.run_no, w.attempt, w.lease_token
