-- prepare clear_mailboxes(uuid)
delete from mailboxes where job_id = $1
