-- prepare seed(uuid, bigint, int, text[], int[], text[], text[], bigint[], timestamptz[], text[])
-- $1 mailbox, $2 folder, $3 run, then arrays: identity, occurrence, source_ref, message_id, size, date, subject.
-- The numbers follow CONTRACTS section 3: a wrong one gives a done row to another message, and that message is lost without a sign.
insert into ledger (mailbox_id, folder_id, run_no, identity_key, occurrence, source_ref, message_id, size_bytes, message_date, subject)
select $1, $2, $3, u.* from unnest($4::text[], $5::int[], $6::text[], $7::text[], $8::bigint[], $9::timestamptz[], $10::text[]) as u
on conflict (folder_id, identity_key, occurrence) do update
set source_ref = excluded.source_ref,
    size_bytes = coalesce(ledger.size_bytes, excluded.size_bytes),
    status     = case when ledger.status = 'Failed' or ledger.error_code = 'engine:source-gone' then 'Pending' else ledger.status end,
    error_code = case when ledger.status = 'Failed' or ledger.error_code = 'engine:source-gone' then null else ledger.error_code end,
    run_no     = case when ledger.status in ('Migrated','Skipped') and ledger.error_code is distinct from 'engine:source-gone'
                      then ledger.run_no else excluded.run_no end
