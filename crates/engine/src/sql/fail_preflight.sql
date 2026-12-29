-- prepare fail_preflight(uuid, int, text)
update jobs set status = 'Draft', plan = null, error_code = $3, version = version + 1
where id = $1 and status = 'PreFlight' and preflight_no = $2 returning version
