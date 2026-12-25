-- prepare use_code(bytea, text[])
update one_time_codes set used_at = now()
where code_hash = $1 and kind = any($2) and used_at is null and expires_at > now()
returning kind, tenant_id, user_id, email
