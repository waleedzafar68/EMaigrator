-- prepare refused_folder(uuid, jsonb)
-- $1 mailbox, $2 the folder that the new mailbox refused. After finish_mailbox, in the same transaction.
update mailboxes set current_folder = $2 where id = $1 and status = 'Failed'
