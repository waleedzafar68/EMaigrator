-- prepare date_verify(bigint, timestamptz)
-- Right after save_verify: the numbers are as old as the begin of their first listing, and a server may have made us wait since.
update folders set verified_at = $2 where id = $1
