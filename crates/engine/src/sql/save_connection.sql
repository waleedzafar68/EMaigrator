-- prepare save_connection(uuid, text, text, text, jsonb)
insert into connections (job_id, side, provider, auth, settings) values ($1, $2, $3, $4, $5)
on conflict (job_id, side) do update
set provider = excluded.provider, auth = excluded.auth, settings = excluded.settings, tested_at = null, test_ok = null, test_code = null
