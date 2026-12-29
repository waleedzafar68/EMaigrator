-- prepare went_on(uuid, uuid)
-- $1 id, $2 token. Both mailboxes answered and good work was done, but no ledger row turned Migrated: the day of retry_later begins anew. attempt stays,
-- so max_attempts ends a mailbox that never comes to its end. Its own statement, as made_progress.
update work set failing_since = null where id = $1 and lease_token = $2 and failing_since is not null
