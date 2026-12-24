-- prepare finish_preflight(uuid, int, jsonb)
-- $1 job, $2 preflight_no, $3 plan. 0 rows: the scan is out of date, drop it.
update jobs set status = 'AwaitingApproval', plan = $3, wizard_step = greatest(wizard_step, 4), error_code = null, version = version + 1
where id = $1 and status = 'PreFlight' and preflight_no = $2 returning version
