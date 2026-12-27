-- prepare forget_errors(uuid)
-- $1 job. What the last scan said about its mailboxes: before the next one, and after a change of a connection
update mailboxes set error_code = null where job_id = $1 and error_code is not null
