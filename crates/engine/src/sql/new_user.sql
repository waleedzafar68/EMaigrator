-- prepare new_user(uuid, uuid, text, text, boolean)
-- No row when the email address is taken.
insert into users (id, tenant_id, email, password_hash, is_admin) values ($1, $2, $3, $4, $5)
on conflict (email) do nothing
returning id
