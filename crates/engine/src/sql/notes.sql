-- prepare notes(uuid)
-- Of the messages that arrived. Only of mailboxes that this run has started, as `results_failures`.
select l.error_code as "error_code!", count(*) as "n!" from ledger l join mailboxes m on m.id = l.mailbox_id
where m.job_id = $1 and l.status = 'Migrated' and l.error_code is not null and m.started_at is not null
group by l.error_code order by l.error_code
