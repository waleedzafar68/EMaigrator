-- prepare put_credential(uuid, uuid, text, uuid, bytea)
insert into credentials (id, job_id, side, mailbox_id, sealed) values ($1, $2, $3, $4, $5)
on conflict (job_id, side, mailbox_id) do update set id = excluded.id, sealed = excluded.sealed, created_at = now()
