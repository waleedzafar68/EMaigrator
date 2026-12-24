-- prepare doorbell(text, text)
select pg_notify($1, $2)
