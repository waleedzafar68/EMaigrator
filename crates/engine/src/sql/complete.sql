-- prepare complete(uuid, uuid)
-- $1 id, $2 token. Same transaction as finish_mailbox.
update work set state = 'done', lease_token = null, lease_owner = null, lease_until = null where id = $1 and lease_token = $2
