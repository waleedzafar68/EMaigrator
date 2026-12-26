-- prepare verify_result(uuid)
select coalesce(sum(f.dest_missing), 0)::int as missing, coalesce(bool_or(m.error_code = 'engine:source-changed'), false) as source_changed
from mailboxes m left join folders f on f.mailbox_id = m.id where m.id = $1
