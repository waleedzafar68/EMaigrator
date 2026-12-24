-- prepare missing_secrets(uuid, text[])
-- $1 job, $2 methods with one secret per mailbox. 0 rows: a run may start. mailbox null: the secret of the connection.
select c.side, c.provider, c.auth, null::text as mailbox from connections c
where c.job_id = $1 and not exists (select 1 from credentials k where k.job_id = $1 and k.side = c.side and k.mailbox_id is null)
union all
select c.side, c.provider, c.auth, a.account
from connections c join mailboxes m on m.job_id = c.job_id
cross join lateral (select case c.side when 'from' then m.source_account else m.dest_account end as account) a
where c.job_id = $1 and c.auth = any($2) and lower(a.account collate "C") <> lower(coalesce(c.settings->>'account', '') collate "C")
  and not exists (select 1 from credentials k where k.mailbox_id = m.id and k.side = c.side)
order by 1, 4 nulls first
