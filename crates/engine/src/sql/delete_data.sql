-- prepare delete_data(uuid)
-- $1 job, after lock_job. "Delete my data", and the ledger retention. Counts and the job row stay.
with j as (update jobs set data_deleted_at = now(), plan = null, include_folders = '[]', exclude_folders = '[]', version = version + 1
           where id = $1 and status in ('Completed','Partial','Failed','Cancelled') and data_deleted_at is null returning id),
     f as (delete from folders where mailbox_id in (select m.id from mailboxes m join j on m.job_id = j.id)),
     n as (update mailboxes set current_folder = null where job_id in (select id from j) and current_folder is not null),
     x as (delete from folder_fixes where mailbox_id in (select m.id from mailboxes m join j on m.job_id = j.id))
delete from credentials where job_id in (select id from j)
