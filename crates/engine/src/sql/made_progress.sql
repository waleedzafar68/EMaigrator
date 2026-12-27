-- prepare made_progress(uuid, uuid)
-- $1 id, $2 token. After any ledger row turns Migrated. Its own statement after the commit: inside a fenced transaction two of them deadlock.
update work set attempt = 0, failing_since = null where id = $1 and lease_token = $2 and attempt <> 0
