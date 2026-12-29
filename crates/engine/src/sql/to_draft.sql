-- prepare to_draft(uuid, int)
update jobs set status = 'Draft', plan = null, error_code = null, wizard_step = greatest(wizard_step, $2), version = version + 1 where id = $1
