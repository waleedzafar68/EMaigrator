-- prepare ids_elsewhere(bigint)
-- $1 folder. What rows of other folders hold: two source folders can go to one destination folder. Also the id of a draft and of a copy whose repair failed.
-- `materialized`, and the mailbox as a value: else PostgreSQL can read the whole index once for each row of the folder.
with mine as materialized (select identity_key from ledger where folder_id = $1)
select l.dest_id from ledger l
where l.mailbox_id = (select mailbox_id from folders where id = $1) and l.folder_id <> $1
  and l.status <> 'Skipped' and l.dest_id is not null and l.identity_key in (select identity_key from mine)
