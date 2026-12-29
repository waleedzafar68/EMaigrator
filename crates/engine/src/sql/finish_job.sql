-- prepare finish_job(uuid)
-- $1 job, after lock_job and finish_mailbox. 0 rows: other mailboxes are still open. Not while desired_state is pause: resume calls it.
update jobs j set
    status = case when j.desired_state = 'cancel' then 'Cancelled'
                  when s.failed = s.n then 'Failed'
                  when s.failed + s.partial + s.cancelled > 0 then 'Partial'
                  else 'Completed' end,
    finished_at = now(), version = j.version + 1
from (select count(*) n,
             count(*) filter (where status = 'Failed') failed,
             count(*) filter (where status = 'Partial') partial,
             count(*) filter (where status = 'Cancelled') cancelled,
             count(*) filter (where status in ('Pending','Running')) open
      from mailboxes where job_id = $1) s
where j.id = $1 and j.status in ('Running','Paused') and s.open = 0
returning j.status, j.run_no
