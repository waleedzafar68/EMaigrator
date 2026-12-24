-- prepare begin_write(bigint)
-- $1 ledger id. attempts > 1 means a repeat: the destination must look before it writes. 0 rows: already done.
update ledger set status = 'Writing', attempts = attempts + 1, updated_at = now()
where id = $1 and status in ('Pending','Writing')
returning attempts, dest_id
