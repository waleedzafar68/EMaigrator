-- prepare mailbox_listed(uuid, int)
update mailboxes set enumerated_run = $2 where id = $1
