-- prepare seed_failed(uuid, bigint, int, text, text, text)
insert into ledger (mailbox_id, folder_id, run_no, identity_key, source_ref, status, error_code)
select $1, $2, $3, $4, $5, 'Failed', $6
where not exists (select 1 from ledger d where d.folder_id = $2 and d.source_ref = $5
    and (d.status = 'Migrated' or (d.run_no = $3 and d.error_code is distinct from 'engine:source-gone')))
on conflict (folder_id, identity_key, occurrence) do update
set source_ref = excluded.source_ref, status = 'Failed', error_code = excluded.error_code, run_no = excluded.run_no, updated_at = now()
where ledger.status not in ('Migrated','Skipped') or ledger.error_code = 'engine:source-gone'
