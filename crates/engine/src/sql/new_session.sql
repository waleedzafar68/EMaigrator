-- prepare new_session(bytea, uuid, text)
-- $3 the hash that was checked. No row when the password has changed since. Waits for a reset that is still open.
insert into sessions (token_hash, user_id, expires_at)
select $1, u.id, now() + interval '12 hours' from users u where u.id = $2 and u.password_hash = $3 for share of u
returning expires_at
