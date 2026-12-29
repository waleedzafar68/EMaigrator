-- prepare folder_error(uuid)
select error_code from folders where mailbox_id = $1 and error_code is not null order by id limit 1
