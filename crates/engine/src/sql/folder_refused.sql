-- prepare folder_refused(bigint, int, text)
with f as (update folders set error_code = $3 where id = $1)
update ledger set status = 'Failed', error_code = $3, run_no = $2, updated_at = now()
where (folder_id = $1 and moved_to is null or moved_to = $1) and status in ('Pending','Writing')
