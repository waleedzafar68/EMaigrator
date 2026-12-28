-- prepare folders_of(uuid)
select id, source_path, native, role, dest_path, enumerated_run, reconciled_run, verified_run, error_code, dest_ref from folders where mailbox_id = $1 order by id
