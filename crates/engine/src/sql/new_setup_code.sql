-- prepare new_setup_code(bytea)
-- No row when a user exists. An install has one setup code: a new one ends the old one.
insert into one_time_codes (code_hash, kind, expires_at)
select $1, 'setup', now() + interval '168 hours' where not exists (select from users)
on conflict (kind) where kind = 'setup' do update set
  code_hash = excluded.code_hash, expires_at = excluded.expires_at, created_at = now(), used_at = null
returning expires_at
