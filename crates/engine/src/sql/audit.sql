-- prepare audit(uuid, bigint, int, text, boolean, uuid)
-- $1 job, $2 after this id, $3 limit, $4 search text (or null), $5 only the failed rows, $6 only this mailbox (or null). `strpos`, not `like`: a `%` is only a `%`.
-- A subject that the job hides can not be found either. Each mailbox gives its first rows through its own index: a page costs the same beside a million rows of
-- other jobs. `(select lower($4))` folds a long text once, not once for each row.
-- What is worth knowing about a message counts once it has arrived, so a row in `Writing` shows no code.
-- The folders of a copied message are those of its copy, also when the message has moved since. Of any other one they are those where the message is now.
with found as materialized (
    select f.id from folders f join mailboxes m on m.id = f.mailbox_id
    where m.job_id = $1 and $4::text is not null
      and (strpos(lower(array_to_string(array(select jsonb_array_elements_text(f.source_path)), '/')), (select lower($4))) > 0
           or strpos(lower(array_to_string(array(select jsonb_array_elements_text(f.dest_path)), '/')), (select lower($4))) > 0)
), page as (
    select l.id from jobs j join mailboxes m on m.job_id = j.id cross join lateral (
        select l.id from ledger l
        where l.mailbox_id = m.id and l.id > $2 and (not $5 or l.status = 'Failed')
          and ($4::text is null or coalesce(case when l.status = 'Migrated' then l.copied_to else l.moved_to end, l.folder_id) in (select id from found) or strpos(lower(l.message_id), (select lower($4))) > 0
               or (j.store_subjects and strpos(lower(l.subject), (select lower($4))) > 0))
        order by l.id limit $3) l
    where j.id = $1 and ($6::uuid is null or m.id = $6)
    order by l.id limit $3
)
select l.id, l.mailbox_id, case when j.store_subjects then l.subject end as subject, l.message_id, l.message_date, f.source_path, f.dest_path,
       l.status, case when l.status <> 'Writing' then l.error_code end as error_code, l.size_bytes
from page join ledger l using (id) join folders f on f.id = coalesce(case when l.status = 'Migrated' then l.copied_to else l.moved_to end, l.folder_id) join mailboxes m on m.id = l.mailbox_id join jobs j on j.id = m.job_id
order by l.id
