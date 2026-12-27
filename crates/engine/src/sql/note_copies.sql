-- prepare note_copies(bigint, bigint[], text[])
-- $1 folder, $2 ledger ids, $3 the copies of another tool. Only in rows that were never written: there `dest_id` is no draft. The rows stay open.
update ledger l set dest_id = u.dest_id, updated_at = now()
from unnest($2::bigint[], $3::text[]) as u(id, dest_id)
where l.id = u.id and l.folder_id = $1 and l.status = 'Pending' and l.attempts = 0 and l.dest_id is null
