-- prepare results_failures(uuid)
-- Only of mailboxes that this run has started, as `results_folders`.
select l.error_code as "error_code!", count(*) as "n!" from ledger l join mailboxes m on m.id = l.mailbox_id
where m.job_id = $1 and l.status = 'Failed' and l.error_code is not null and m.started_at is not null
group by l.error_code order by count(*) desc, l.error_code
