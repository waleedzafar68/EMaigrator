-- prepare add_mailbox(uuid, uuid, int, text, text)
insert into mailboxes (id, job_id, position, source_account, dest_account) values ($1, $2, $3, $4, $5)
