-- prepare old_ledgers(int)
select id from jobs where finished_at < now() - make_interval(days => $1) and data_deleted_at is null
  and status in ('Completed','Partial','Failed','Cancelled')
