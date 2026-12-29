-- prepare dead_open
-- Dead items that left their mailbox or their scan open. No mail: its job is finished already.
select w.job_id, w.kind, w.mailbox_id, w.run_no
from work w join jobs j on j.id = w.job_id left join mailboxes m on m.id = w.mailbox_id
where w.state = 'dead'
  and ((w.kind = 'mailbox' and w.run_no = j.run_no and m.status in ('Pending','Running'))
    or (w.kind = 'preflight' and w.run_no = j.preflight_no and j.status = 'PreFlight'))
