-- prepare connections_of(uuid)
select side, provider, auth, settings, tested_at, test_ok, test_code from connections where job_id = $1
