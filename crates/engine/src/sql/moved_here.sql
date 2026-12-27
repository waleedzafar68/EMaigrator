-- prepare moved_here(uuid, bigint, int, text[], text[])
-- $1 mailbox, $2 folder, $3 run, then arrays of what it lists: source_ref, identity (null: unreadable). Only for a source that keeps the id of a message that moves.
-- One message has one row that counts. A row that nobody ever wrote ends as gone, and `seed` makes a new one in this folder: no copy has its key. It stays because a tool can have
-- made a copy there: then nobody knows whose copy that is.
-- Any other row stays in its first folder and gets the mark; the rest changes as in `seed`. A draft gets none: at Microsoft 365 it keeps its id when it is sent.
with listed as (
    select * from unnest($4::text[], $5::text[]) as u(source_ref, identity_key)
), never_written as (
    update ledger l
    set status = 'Skipped', error_code = 'engine:source-gone', run_no = $3, moved_to = null, updated_at = now()
    from listed u
    where l.mailbox_id = $1 and l.source_ref = u.source_ref and l.folder_id <> $2 and l.attempts = 0 and l.dest_id is null
      and l.error_code is distinct from 'engine:source-gone'
)
update ledger l
set moved_to   = nullif($2, l.folder_id),
    status     = case when l.status = 'Failed' or l.error_code = 'engine:source-gone' then 'Pending' else l.status end,
    error_code = case when l.status = 'Failed' or l.error_code = 'engine:source-gone' then null else l.error_code end,
    run_no     = case when l.status in ('Migrated','Skipped') and l.error_code is distinct from 'engine:source-gone' then l.run_no else $3 end
from listed u, folders f
where l.mailbox_id = $1 and l.source_ref = u.source_ref and l.identity_key = coalesce(u.identity_key, l.identity_key)
  and (l.folder_id = $2 and l.moved_to is not null or l.folder_id <> $2 and (l.attempts > 0 or l.dest_id is not null))
  and f.id = l.folder_id and f.role <> 'drafts'
returning l.source_ref, l.folder_id <> $2 as is_elsewhere
