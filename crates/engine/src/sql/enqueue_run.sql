-- prepare enqueue_run(uuid, int)
-- $1 job, $2 run. Same transaction as start_run.
insert into work (id, kind, lane, job_id, mailbox_id, run_no, max_attempts)
select gen_random_uuid(), 'mailbox', 'dest:' || j.to_provider || ':' || encode(sha256(convert_to(lower(m.dest_account collate "C"), 'UTF8')), 'hex'),
       j.id, m.id, $2, 1000
from mailboxes m join jobs j on j.id = m.job_id where j.id = $1
