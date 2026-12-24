-- prepare save_test(uuid, text, boolean, text, jsonb, uuid)
update connections set tested_at = now(), test_ok = $3, test_code = $4
where job_id = $1 and side = $2 and settings = $5
  and exists (select 1 from credentials c where c.id = $6 and c.job_id = $1 and c.side = $2)
