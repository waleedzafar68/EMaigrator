-- prepare credential_for(uuid, text, uuid, boolean)
-- $1 job, $2 side, $3 mailbox, $4 may the secret of the connection be used for this mailbox (R-36)
select id, sealed from credentials where job_id = $1 and side = $2 and (mailbox_id = $3 or ($4 and mailbox_id is null))
order by mailbox_id nulls last limit 1
