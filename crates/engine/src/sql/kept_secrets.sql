-- prepare kept_secrets(uuid)
select c.id, lower(m.source_account collate "C") as source, c.sealed, c.created_at
from credentials c join mailboxes m on m.id = c.mailbox_id
where c.job_id = $1 and c.side = 'from'
