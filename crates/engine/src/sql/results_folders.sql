-- prepare results_folders(uuid)
-- The counts as in `counts`. The numbers of the check, and the refusal, only when they are of this run: the first claim of a mailbox in a run
-- clears the refusals, and a run that was cancelled before it has opened no folder.
select f.mailbox_id, f.source_path, f.dest_path, case when m.started_at is not null then f.error_code end as error_code, count(l.id)::int as "total!",
       (count(l.id) filter (where l.status = 'Migrated' and l.run_no = j.run_no))::int as "migrated!",
       (count(l.id) filter (where l.status = 'Skipped' or (l.status = 'Migrated' and l.run_no < j.run_no)))::int as "skipped!",
       (count(l.id) filter (where l.status = 'Failed'))::int as "failed!",
       case when f.verified_run = j.run_no then f.source_count end as source_count,
       case when f.verified_run = j.run_no then f.dest_found end as dest_found,
       case when f.verified_run = j.run_no then f.dest_missing end as dest_missing
from jobs j join mailboxes m on m.job_id = j.id join folders f on f.mailbox_id = m.id left join ledger l on l.folder_id = f.id
where j.id = $1 group by j.id, m.id, f.id order by m.position, f.source_path
