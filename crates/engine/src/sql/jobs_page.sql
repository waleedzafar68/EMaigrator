-- prepare jobs_page(uuid, text, text, uuid, bigint)
select * from jobs j
where ($1::uuid is null or j.tenant_id = $1) and ($2::text is null or j.status = $2)
  and ($3::text is null or exists (select 1 from mailboxes m where m.job_id = j.id
       and (position(lower($3) in lower(m.source_account)) > 0 or position(lower($3) in lower(m.dest_account)) > 0)))
  and ($4::uuid is null or j.id < $4)
order by j.id desc limit $5
