-- prepare set_scope(uuid, boolean, jsonb, jsonb, timestamptz, timestamptz, boolean, timestamptz)
update jobs set is_batch = $2, include_folders = $3, exclude_folders = $4, since = $5, before = $6, store_subjects = $7,
    keep_secrets_until = case when $8::timestamptz is null then null else least($8, now() + interval '14 days') end where id = $1
