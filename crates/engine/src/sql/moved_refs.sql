-- prepare moved_refs(uuid, text[])
-- $1 mailbox, $2 references that a folder shows and no row of it has. Those of copied or failed messages that this run listed in another folder. `drafts` as in `moved_here`.
select l.source_ref from ledger l join folders f on f.id = l.folder_id
where l.mailbox_id = $1 and l.source_ref = any($2) and l.status in ('Migrated','Failed') and f.role <> 'drafts'
