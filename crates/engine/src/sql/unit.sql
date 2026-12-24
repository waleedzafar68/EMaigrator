-- prepare unit(uuid)
select j.tenant_id, j.status, j.mode, j.run_no, j.from_provider, j.to_provider, j.include_folders, j.exclude_folders, j.since, j.before, j.store_subjects,
       m.source_account, m.dest_account, m.enumerated_run
from mailboxes m join jobs j on j.id = m.job_id where m.id = $1
