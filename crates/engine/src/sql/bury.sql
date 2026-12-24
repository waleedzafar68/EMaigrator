-- prepare bury
-- run before every claim round: a dead item blocks its lane. Items whose worker died on the last attempt. Then finish_mailbox(…, 'Failed', 'engine:worker-gave-up') for each.
update work set state = 'dead', last_error = coalesce(last_error, 'engine:worker-gave-up'),
    lease_token = null, lease_owner = null, lease_until = null
where state = 'leased' and lease_until < now() and attempt >= max_attempts
returning id, kind, job_id, mailbox_id
