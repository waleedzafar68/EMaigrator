-- prepare results_matched(uuid)
-- Null while nobody knows: a mailbox was not compared to its end in this run. One fault anywhere in the rest is a no.
select case when j.finished_at is null or j.data_deleted_at is not null
              or bool_or(m.status not in ('Completed', 'Partial') or m.enumerated_run is distinct from j.run_no)
              or bool_or(f.id is not null and (f.error_code is not null or f.verified_run is distinct from j.run_no)) then null
            else bool_and(m.status = 'Completed' and m.error_code is null and m.failed = 0
                          and (f.id is null or f.dest_missing = 0) is true) end as matched
from jobs j join mailboxes m on m.job_id = j.id left join folders f on f.mailbox_id = m.id where j.id = $1 group by j.id
