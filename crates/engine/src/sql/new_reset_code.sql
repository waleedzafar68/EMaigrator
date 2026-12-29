-- prepare new_reset_code(bytea, uuid)
-- No row within a minute of the last code, or when 3 are open. Only with the user locked.
insert into one_time_codes (code_hash, kind, user_id, expires_at)
select $1, 'reset', $2, now() + interval '1 hour'
where (select count(*) < 3 and coalesce(max(created_at) <= now() - interval '1 minute', true)
       from one_time_codes where kind = 'reset' and user_id = $2 and used_at is null and expires_at > now())
returning expires_at
