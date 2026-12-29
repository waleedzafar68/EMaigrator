-- prepare delete_job(uuid)
delete from jobs where id = $1
