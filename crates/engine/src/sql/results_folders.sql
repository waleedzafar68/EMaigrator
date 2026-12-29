-- prepare results_folders(uuid)
-- The counts as in `counts`. Only the folders of mailboxes that this run has started: the numbers of the others are 0. The numbers of the check only when they are of this run.
-- A message that moved at the source counts for the folder where it is now.
-- In the order of a tree: a folder comes before its subfolders.
select f.mailbox_id, f.source_path, f.dest_path, f.error_code, count(l.id)::int as "total!",
       (count(l.id) filter (where l.status = 'Migrated' and l.run_no = j.run_no))::int as "migrated!",
       (count(l.id) filter (where l.status = 'Skipped' or (l.status = 'Migrated' and l.run_no < j.run_no)))::int as "skipped!",
       (count(l.id) filter (where l.status = 'Failed'))::int as "failed!",
       (count(l.id) filter (where l.status = 'Failed' and l.error_code in ('engine:same-message-id', 'engine:attachments-differ', 'engine:attachment-unreadable')))::int as "to_compare!",
       case when f.verified_run = j.run_no then f.source_count end as source_count,
       case when f.verified_run = j.run_no then f.dest_found end as dest_found,
       case when f.verified_run = j.run_no then f.dest_missing end as dest_missing
from jobs j join mailboxes m on m.job_id = j.id join folders f on f.mailbox_id = m.id
left join ledger l on l.mailbox_id = m.id and coalesce(l.moved_to, l.folder_id) = f.id and l.error_code is distinct from 'engine:source-gone'
where j.id = $1 and m.started_at is not null group by j.id, m.id, f.id
order by m.position, array(select jsonb_array_elements_text(f.source_path))
