-- prepare own_secrets(uuid)
-- mailboxes with a password of their own. Without those that the retention loop takes next: the days are the ones of old_secrets
select c.mailbox_id from credentials c join jobs j on j.id = c.job_id
where c.job_id = $1 and c.side = 'from' and c.mailbox_id is not null
  and (j.status in ('Completed','Partial','Failed','Cancelled') and coalesce(j.keep_secrets_until, now()) <= now()
       and (c.created_at <= j.finished_at or c.created_at < now() - interval '24 hours')) is not true
  and (j.status in ('Draft','AwaitingApproval') and c.created_at < now() - interval '30 days') is not true
