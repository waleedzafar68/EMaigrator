-- prepare save_folder(uuid, jsonb, text, text, jsonb)
insert into folders (mailbox_id, source_path, native, role, dest_path) values ($1, $2, $3, $4, $5)
on conflict (mailbox_id, source_path) do update set native = excluded.native, role = excluded.role
returning id, source_path, native, role, dest_path, enumerated_run, reconciled_run, verified_run, error_code, dest_ref
