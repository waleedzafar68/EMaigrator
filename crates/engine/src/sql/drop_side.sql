-- prepare drop_side(uuid, text)
with c as (delete from connections where job_id = $1 and side = $2)
delete from credentials where job_id = $1 and side = $2
