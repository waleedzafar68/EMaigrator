-- prepare open_code(bytea, text[])
-- Whether a code would work, before the slow work of a password hash. use_code decides. taken: the invited address has an account by now.
select email, user_id, exists (select from users u where u.email = one_time_codes.email) as "taken!" from one_time_codes
where code_hash = $1 and kind = any($2) and used_at is null and expires_at > now()
