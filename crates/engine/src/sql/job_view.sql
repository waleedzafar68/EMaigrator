-- prepare job_view(uuid[])
-- Without the plan: it holds the folder names of whole mailboxes, and no view shows it. Mailboxes and folders are summed apart: one join
-- would count a mailbox once for each of its folders. A folder keeps its "backfilled" of an earlier run until this run lists it.
-- While a mailbox of the run is not counted, the total is at least what the scan found: else a batch looks almost done when it begins.
with boxes as (
    select m.job_id, count(*) as mailboxes, sum(total) as total, sum(migrated) as migrated, sum(skipped) as skipped, sum(failed) as failed,
           sum(msgs_per_min) as msgs_per_min, bool_or(throttled_until > now()) as throttled,
           bool_or(m.status in ('Pending', 'Running') and m.enumerated_run is distinct from j.run_no) as uncounted
    from mailboxes m join jobs j on j.id = m.job_id where j.id = any($1) group by m.job_id
), dirs as (
    select j.id as job_id, count(*) as folders, count(*) filter (where f.reconciled_run = j.run_no) as done,
           sum(f.backfilled) filter (where f.enumerated_run = j.run_no) as backfilled
    from folders f join mailboxes m on m.id = f.mailbox_id join jobs j on j.id = m.job_id
    where j.id = any($1) group by j.id
)
select j.id, j.tenant_id, j.status, j.desired_state, j.mode as job_mode, j.run_no, j.preflight_no, j.version, j.from_provider, j.to_provider, j.is_batch, j.wizard_step,
       j.include_folders, j.exclude_folders, j.since, j.before, j.store_subjects, j.keep_secrets_until, j.error_code,
       j.created_at, j.started_at, j.finished_at, j.data_deleted_at,
       coalesce(b.mailboxes, 0) as "mailboxes!", coalesce(b.msgs_per_min, 0) as "msgs_per_min!", coalesce(b.throttled, false) as "throttled!",
       least(greatest(coalesce(b.total, 0), case when b.uncounted and j.status in ('Running', 'Paused')
           then (j.plan->'estimate'->>'messageCount')::numeric end), 2147483647)::int as "total!", least(coalesce(b.migrated, 0), 2147483647)::int as "migrated!",
       least(coalesce(b.skipped, 0), 2147483647)::int as "skipped!", least(coalesce(b.failed, 0), 2147483647)::int as "failed!",
       coalesce(d.folders, 0) as "folders!", coalesce(d.done, 0) as "folders_done!", coalesce(d.backfilled, 0) as "backfilled!",
       (select jsonb_agg(jsonb_build_object('side', c.side, 'auth', c.auth, 'spec', c.settings, 'has_secret', exists (
                    select 1 from credentials k where k.job_id = c.job_id and k.side = c.side and k.mailbox_id is null),
                'tested_at', c.tested_at, 'test_ok', c.test_ok, 'test_code', c.test_code) order by c.side)
        from connections c where c.job_id = j.id) as connections
from jobs j left join boxes b on b.job_id = j.id left join dirs d on d.job_id = j.id
where j.id = any($1) order by j.id desc
