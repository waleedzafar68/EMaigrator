-- prepare taken_ids(bigint)
-- $1 ledger id. The copies of the other messages of the mailbox with this identity. Each id names the folder in which the copy lies, so where the source has the message now says nothing here:
-- `folder_id` is only the way to the index, and each row of the mailbox has one, moved or not.
select o.dest_id as "dest_id!" from ledger l join folders f on f.id = l.folder_id
join folders g on g.mailbox_id = f.mailbox_id
join ledger o on o.folder_id = g.id and o.identity_key = l.identity_key
where l.id = $1 and o.id <> l.id and o.status = 'Migrated' and o.dest_id is not null order by o.id
