-- prepare wish(uuid, uuid)
-- $1 id, $2 token. 0 rows: lease lost.
select j.desired_state from work w join jobs j on j.id = w.job_id where w.id = $1 and w.lease_token = $2
