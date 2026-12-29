-- prepare own_secrets(uuid, bytea[])
-- $1 job, $2 how the envelopes begin that no key fits (as in missing_secrets). Mailboxes with a password of their own that still counts.
-- Left out: what no key fits, what old_secrets takes next from a finished job, and what is older than 30 days before the first run.
-- Not looked at: the 30 days of a paused job and of a program that was killed, after which old_secrets takes them too
select c.mailbox_id from credentials c join jobs j on j.id = c.job_id
where c.job_id = $1 and c.side = 'from' and c.mailbox_id is not null
  and case when octet_length(c.sealed) > 2 then substring(c.sealed for 2 + get_byte(c.sealed, 1)) = any($2) else false end is not true
  and (j.status in ('Completed','Partial','Failed','Cancelled') and coalesce(j.keep_secrets_until, now()) <= now()
       and (c.created_at <= j.finished_at or c.created_at < now() - interval '24 hours')) is not true
  and (j.status in ('Draft','AwaitingApproval') and c.created_at < now() - interval '30 days') is not true
