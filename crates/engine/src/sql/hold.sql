-- prepare hold(uuid)
update work set state = 'held' where job_id = $1 and state = 'ready' and kind = 'mailbox'
