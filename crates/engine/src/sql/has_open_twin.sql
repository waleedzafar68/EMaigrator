-- prepare has_open_twin(bigint)
-- $1 ledger id. Whether another message of the mailbox with this identity was sent and is not done, or left the old mailbox after that. Its copy can be there, and nobody knows the id.
select exists(select from ledger l join folders f on f.id = l.folder_id
join folders g on g.mailbox_id = f.mailbox_id
join ledger o on o.folder_id = g.id and o.identity_key = l.identity_key
where l.id = $1 and o.id <> l.id and o.status <> 'Migrated' and o.attempts > 0) as "is_there!"
