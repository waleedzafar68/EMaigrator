-- prepare resume(uuid)
-- $1 job, after lock_job. 0 rows: 409. Cancel wins, so not after a cancel. Then unhold.
update jobs set status = 'Running', desired_state = 'run', version = version + 1 where id = $1 and status = 'Paused' and desired_state <> 'cancel' returning run_no
