-- prepare mailboxes_of(uuid[])
-- `waits_for` and `waits_until`: why an open mailbox is back in the queue, and when its next try is. What a crash and an error of the database leave there is no reason to show.
with waits as (
    select distinct on (mailbox_id) mailbox_id, last_error, run_at from work
    where job_id = any($1) and kind = 'mailbox' and state = 'ready' and run_at > now() and last_error not in ('engine:worker-gave-up', 'engine:unreachable')
    order by mailbox_id, run_at)
select m.*, w.last_error as "waits_for?", w.run_at as "waits_until?"
from mailboxes m left join waits w on w.mailbox_id = m.id and m.status in ('Pending','Running')
where m.job_id = any($1) order by m.job_id, m.position
