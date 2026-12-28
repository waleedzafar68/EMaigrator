-- prepare new_invite(bytea, uuid, text, uuid)
-- $4: who made it. The invite goes with that account. No row when the email address has an account.
insert into one_time_codes (code_hash, kind, tenant_id, email, user_id, expires_at)
select $1, 'invite', $2, $3, $4, now() + interval '168 hours' where not exists (select from users where email = $3)
returning expires_at
