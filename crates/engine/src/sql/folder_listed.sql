-- prepare folder_listed(bigint, int)
update folders set enumerated_run = $2, backfilled = 0 where id = $1
