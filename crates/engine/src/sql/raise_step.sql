-- prepare raise_step(uuid, int)
update jobs set wizard_step = greatest(wizard_step, $2) where id = $1
