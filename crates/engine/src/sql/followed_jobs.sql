-- prepare followed_jobs(uuid, uuid[], uuid, bigint)
-- $1 tenant (null: any), $2 only these jobs (or null), $3 none that is older than this one (or null), $4 at most so many (or null)
select id, status, version from jobs
where ($1::uuid is null or tenant_id = $1) and ($2::uuid[] is null or id = any($2)) and ($3::uuid is null or id >= $3)
order by id desc limit $4
