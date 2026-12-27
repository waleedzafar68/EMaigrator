-- prepare begin_write(bigint)
-- $1 ledger id. attempts > 1 means a repeat: the destination must look before it writes, and it takes `dest_id` for our draft.
-- In a row that was never written `dest_id` is the copy of another tool, so it is forgotten here. 0 rows: already done.
update ledger set status = 'Writing', attempts = attempts + 1, dest_id = case when attempts > 0 then dest_id end, updated_at = now()
where id = $1 and status in ('Pending','Writing')
returning attempts, dest_id
