-- prepare cancel(uuid)
-- $1 job, after lock_job. 0 rows: 409. Then cancel_idle, then finish_job. A leased mailbox ends itself.
update jobs set desired_state = 'cancel', version = version + 1,
    status = case when status in ('PreFlight','AwaitingApproval') then 'Cancelled' else status end,
    finished_at = case when status in ('PreFlight','AwaitingApproval') then now() end
where id = $1 and status in ('PreFlight','AwaitingApproval','Running','Paused') returning status, run_no
