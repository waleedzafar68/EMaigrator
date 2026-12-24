-- prepare pause(uuid)
-- $1 job, after lock_job. 0 rows: 409. Cancel wins, so not after a cancel. Then hold.
update jobs set status = 'Paused', desired_state = 'pause', paused_at = now(), version = version + 1 where id = $1 and status = 'Running' and desired_state <> 'cancel' returning run_no
