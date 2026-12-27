-- prepare recount(uuid[])
-- $1 mailboxes that nobody works on any more. The counts as in `counts`. One that this run has not started keeps its zeros.
with counted as (
    select m.id, count(l.id) as total, count(l.id) filter (where l.status = 'Migrated' and l.run_no = j.run_no) as migrated,
           count(l.id) filter (where l.status = 'Skipped' or (l.status = 'Migrated' and l.run_no < j.run_no)) as skipped,
           count(l.id) filter (where l.status = 'Failed') as failed
    from mailboxes m join jobs j on j.id = m.job_id
    left join ledger l on l.mailbox_id = m.id and l.error_code is distinct from 'engine:source-gone'
    where m.id = any($1) and m.started_at is not null group by m.id
)
update mailboxes m set total = c.total, migrated = c.migrated, skipped = c.skipped, failed = c.failed from counted c where m.id = c.id
