-- prepare jobs_page(uuid, text, text, uuid, bigint)
-- Every column but the plan: it holds the folder names of whole mailboxes, and no list shows it
select id, tenant_id, created_by, status, mode, desired_state, run_no, from_provider, to_provider, is_batch, wizard_step, include_folders,
       exclude_folders, since, before, store_subjects, keep_secrets_until, preflight_no, null::jsonb as plan, error_code, version,
       created_at, started_at, finished_at, paused_at, data_deleted_at
from jobs j
where ($1::uuid is null or j.tenant_id = $1) and ($2::text is null or j.status = $2)
  and ($3::text is null or exists (select 1 from mailboxes m where m.job_id = j.id
       and (position(lower($3) in lower(m.source_account)) > 0 or position(lower($3) in lower(m.dest_account)) > 0)))
  and ($4::uuid is null or j.id < $4)
order by j.id desc limit $5
