-- prepare set_providers(uuid, text, text)
update jobs set from_provider = $2, to_provider = $3 where id = $1
