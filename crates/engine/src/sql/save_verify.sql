-- prepare save_verify(bigint, int, int, int, int, timestamptz)
-- $6 the time of the database before the first listing of this folder: a server may make us wait between the two listings.
update folders set source_count = $2, dest_found = $3, dest_missing = $4, verified_run = $5, verified_at = $6 where id = $1
