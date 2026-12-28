-- prepare adopt(bigint, int, bigint[], text[])
-- A row in `Writing` can have the note of its draft, and keeps it.
update ledger l set status = 'Migrated', dest_id = u.dest_id,
    run_no = case when l.status = 'Writing' then $2 else $2 - 1 end, updated_at = now()
from unnest($3::bigint[], $4::text[]) as u(id, dest_id)
where l.id = u.id and coalesce(l.moved_to, l.folder_id) = $1 and l.status in ('Pending','Writing')
