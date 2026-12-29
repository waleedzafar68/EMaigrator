-- prepare email_facts(uuid, int)
-- $1 job, $2 run. No row: nobody to write to, sent already, or a newer run has begun: the counts of this one are gone.
select u.email, j.from_provider, j.to_provider, c.settings ->> 'kind' as source_kind, e.status,
       sum(m.migrated)::int as migrated, sum(m.skipped)::int as skipped, sum(m.failed)::int as failed,
       count(*) filter (where m.status <> 'Completed')::int as unfinished, count(*)::int as mailboxes,
       bool_or(m.error_code = 'engine:source-changed') as source_changed,
       bool_and(j.data_deleted_at is not null) as is_deleted,
       -- No folder was listed. After the deletion only the numbers tell that nothing was there.
       bool_and(case when j.data_deleted_at is null then not exists (select from folders f where f.mailbox_id = m.id) else m.total = 0 end) as is_empty,
       -- The deletion takes the codes, and with them how many a person has to compare.
       bool_and(j.data_deleted_at is not null and j.mode = 'reconcile') as is_mixed,
       -- Mail of two old mailboxes in one new one. Only A to Z are folded, as in core.
       count(*) filter (where m.total > 0) > count(distinct lower(m.dest_account collate "C")) filter (where m.total > 0) as shared,
       (select count(*)::int from ledger l join mailboxes b on b.id = l.mailbox_id where b.job_id = $1 and b.started_at is not null and l.status = 'Failed'
          and l.error_code in ('engine:same-message-id', 'engine:attachments-differ', 'engine:attachment-unreadable')) as to_compare
from job_emails e join jobs j on j.id = e.job_id and j.run_no = e.run_no
join users u on u.id = j.created_by join mailboxes m on m.job_id = j.id
left join connections c on c.job_id = j.id and c.side = 'from'
where e.job_id = $1 and e.run_no = $2 and e.sent_at is null
group by u.email, j.from_provider, j.to_provider, c.settings, e.status
