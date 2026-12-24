-- prepare start_preflight(uuid)
update jobs set status = 'PreFlight', preflight_no = preflight_no + 1, plan = null, error_code = null, version = version + 1
where id = $1 returning preflight_no
