-- prepare drop_fixes(uuid)
delete from folder_fixes where mailbox_id in (select id from mailboxes where job_id = $1)
