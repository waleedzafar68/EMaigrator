-- prepare fixes_of(uuid)
select source_path, action, new_name from folder_fixes where mailbox_id = $1 order by source_path, action
