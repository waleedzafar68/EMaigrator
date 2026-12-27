-- prepare add_backfilled(bigint)
update folders set backfilled = backfilled + 1 where id = $1
