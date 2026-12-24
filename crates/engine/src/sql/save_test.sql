-- prepare save_test(uuid, text, boolean, text)
update connections set tested_at = now(), test_ok = $3, test_code = $4 where job_id = $1 and side = $2
