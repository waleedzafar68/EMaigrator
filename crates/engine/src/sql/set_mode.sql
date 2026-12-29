-- prepare set_mode(uuid, text)
update jobs set mode = $2 where id = $1
