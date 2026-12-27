-- prepare note_mailbox_errors(uuid, uuid[], text[], int)
-- $4 preflight_no. After lock_job and before the end of the scan. 0 rows: the scan is out of date
update mailboxes m set error_code = e.code
from unnest($2::uuid[], $3::text[]) as e (id, code), jobs j
where m.id = e.id and m.job_id = $1 and j.id = $1 and j.status = 'PreFlight' and j.preflight_no = $4
