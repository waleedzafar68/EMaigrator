-- prepare cancel_unstarted(uuid)
-- $1 job. After a cancel from PreFlight or AwaitingApproval: its mailboxes have no work item.
update mailboxes set status = 'Cancelled', finished_at = now() where job_id = $1 and status = 'Pending'
