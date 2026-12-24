-- prepare close_gone(bigint, int)
-- $1 folder, $2 run. After a folder is fully listed: open or failed rows the source no longer has.
update ledger set status = 'Skipped', error_code = 'engine:source-gone', run_no = $2, updated_at = now()
where folder_id = $1 and run_no < $2 and status in ('Pending','Writing','Failed')
