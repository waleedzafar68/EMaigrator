-- prepare finish_mailbox(uuid, text, text)
-- $1 mailbox, $2 status, $3 error code
update mailboxes set status = $2, error_code = $3, finished_at = now(), current_folder = null, msgs_per_min = 0, throttled_until = null
where id = $1 and status in ('Pending','Running')
