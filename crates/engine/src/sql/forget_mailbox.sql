-- prepare forget_mailbox(uuid)
-- The step before the scope, which has to be saved again
with m as (delete from mailboxes where job_id = $1)
update jobs set wizard_step = 2 where id = $1
