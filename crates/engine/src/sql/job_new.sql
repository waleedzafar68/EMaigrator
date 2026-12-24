-- prepare job_new(uuid, uuid, uuid)
insert into jobs (id, tenant_id, created_by) values ($1, $2, $3)
