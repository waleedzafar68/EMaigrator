-- prepare note_mailbox_errors(uuid, uuid[], text[])
update mailboxes m set error_code = e.code
from unnest($2::uuid[], $3::text[]) as e (id, code) where m.id = e.id and m.job_id = $1
