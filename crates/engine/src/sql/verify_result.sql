-- prepare verify_result(uuid)
select (coalesce(sum(f.dest_missing) filter (where f.verified_run = j.run_no), 0))::int as missing,
       coalesce(bool_or(f.id is not null and f.error_code is null and f.verified_run is distinct from j.run_no), false) as unchecked,
       coalesce(bool_or(m.error_code = 'engine:source-changed'), false) as source_changed
from mailboxes m join jobs j on j.id = m.job_id left join folders f on f.mailbox_id = m.id where m.id = $1
