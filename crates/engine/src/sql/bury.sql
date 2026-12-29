-- prepare bury
-- run before every claim round: a dead item blocks its lane. Items whose worker died on the last attempt. Then finish_mailbox(…, 'Failed', 'engine:worker-gave-up') for each.
-- skip locked here and in free_lane: two callers never wait for each other, and nobody waits for a frozen worker.
with gone as materialized (
    select id from work where state = 'leased' and lease_until < now() and attempt >= max_attempts
    for update skip locked)
update work w set state = 'dead', last_error = coalesce(w.last_error, 'engine:worker-gave-up'),
    lease_token = null, lease_owner = null, lease_until = null
from gone where w.id = gone.id
returning w.id, w.kind, w.job_id, w.mailbox_id
