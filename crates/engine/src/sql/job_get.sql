-- prepare job_get(uuid, uuid)
select * from jobs where id = $1 and ($2::uuid is null or tenant_id = $2)
