-- prepare save_verify(bigint, int, int, int, int)
update folders set source_count = $2, dest_found = $3, dest_missing = $4, verified_run = $5, verified_at = now() where id = $1
