-- prepare mailboxes_of(uuid[])
select * from mailboxes where job_id = any($1) order by job_id, position
