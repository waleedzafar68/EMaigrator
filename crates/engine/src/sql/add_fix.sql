-- prepare add_fix(uuid, jsonb, text, text)
insert into folder_fixes (mailbox_id, source_path, action, new_name) values ($1, $2, $3, $4)
on conflict (mailbox_id, source_path, action) do nothing
