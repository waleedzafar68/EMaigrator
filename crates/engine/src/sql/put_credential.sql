-- prepare put_credential(uuid, uuid, text, uuid, bytea, timestamptz)
-- $6 the date of a password that is only kept, null for a new one
-- clock_timestamp: now() is the start of the transaction, which can lie before the end of the job
insert into credentials (id, job_id, side, mailbox_id, sealed, created_at) values ($1, $2, $3, $4, $5, coalesce($6, clock_timestamp()))
on conflict (job_id, side, mailbox_id) do update set id = excluded.id, sealed = excluded.sealed, created_at = excluded.created_at
