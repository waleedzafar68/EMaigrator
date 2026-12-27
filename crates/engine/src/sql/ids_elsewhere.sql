-- prepare ids_elsewhere(bigint)
-- $1 folder. What rows of other folders hold: two source folders can go to one destination folder. Also the id of a draft and of a copy whose repair failed.
select l.dest_id from folders f join ledger l on l.mailbox_id = f.mailbox_id and l.folder_id <> f.id
where f.id = $1 and l.status <> 'Skipped' and l.dest_id is not null and l.identity_key in (select identity_key from ledger where folder_id = $1)
