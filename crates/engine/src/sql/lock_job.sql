-- prepare lock_job(uuid)
-- always the FIRST lock in a transaction that also touches work or mailboxes: finish, pause, resume, cancel
select status, desired_state, run_no from jobs where id = $1 for update
