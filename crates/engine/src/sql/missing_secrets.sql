-- prepare missing_secrets(uuid, text[], bytea[])
-- $1 job, $2 methods with one secret per mailbox, $3 how the envelopes begin that no key fits. 0 rows: a run may start. mailbox null: the secret of the connection.
with k as not materialized (
    select side, mailbox_id, case when octet_length(sealed) > 2 then substring(sealed for 2 + get_byte(sealed, 1)) = any($3) else false end as lost
    from credentials where job_id = $1)
select c.side, c.provider, c.auth, null::text as mailbox from connections c
where c.job_id = $1 and not exists (select 1 from k where k.side = c.side and k.mailbox_id is null and not k.lost)
union all
select c.side, c.provider, c.auth, a.account
from connections c join mailboxes m on m.job_id = c.job_id
cross join lateral (select case c.side when 'from' then m.source_account else m.dest_account end as account) a
where c.job_id = $1 and c.auth = any($2)
  and coalesce((select k.lost from k where k.mailbox_id = m.id and k.side = c.side),
               lower(a.account collate "C") <> lower(coalesce(c.settings->>'account', '') collate "C"))
order by 1, 4 nulls first
