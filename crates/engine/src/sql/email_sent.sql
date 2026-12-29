-- prepare email_sent(uuid, int)
-- $1 job, $2 run. Same transaction as complete, after the mail server took the mail.
update job_emails set sent_at = now() where job_id = $1 and run_no = $2 and sent_at is null
