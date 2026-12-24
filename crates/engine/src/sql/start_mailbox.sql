-- prepare start_mailbox(uuid)
update mailboxes set status = 'Running', started_at = coalesce(started_at, now()) where id = $1 and status in ('Pending','Running')
