-- prepare mailboxes_of(uuid)
select * from mailboxes where job_id = $1 order by position
