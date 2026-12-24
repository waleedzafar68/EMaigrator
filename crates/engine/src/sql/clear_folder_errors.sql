-- prepare clear_folder_errors(uuid)
update folders set error_code = null where mailbox_id = $1 and error_code is not null
