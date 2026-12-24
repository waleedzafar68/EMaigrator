-- prepare raise_version(uuid)
update jobs set version = version + 1 where id = $1
