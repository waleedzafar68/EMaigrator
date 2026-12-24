-- prepare audit(uuid, bigint, int, text, boolean, uuid)
-- $1 job, $2 after this id, $3 limit, $4 search text (or null), $5 only the failed rows, $6 only this mailbox (or null). `strpos`, not `like`: a `%` is only a `%`.
select l.id, l.mailbox_id, l.subject, l.message_id, l.message_date, f.source_path, f.dest_path, l.status, l.error_code, l.size_bytes
from ledger l join mailboxes m on m.id = l.mailbox_id join folders f on f.id = l.folder_id
where m.job_id = $1 and l.id > $2
  and ($4::text is null or strpos(lower(concat_ws(' ', l.subject, l.message_id, f.source_path::text)), lower($4)) > 0)
  and (not $5 or l.status = 'Failed') and ($6::uuid is null or l.mailbox_id = $6)
order by l.id limit $3
