-- prepare credential_for(uuid, text, uuid, boolean, text, jsonb)
-- $1 job, $2 side, $3 mailbox, $4 may the secret of the connection be used for this mailbox (R-36), $5 method and $6 settings of the
-- connection that the caller will open. 0 rows when it is not the stored one any more: a new password never goes to the old server
select id, sealed from credentials where job_id = $1 and side = $2 and (mailbox_id = $3 or ($4 and mailbox_id is null))
    and exists (select 1 from connections c where c.job_id = $1 and c.side = $2 and c.auth = $5 and c.settings = $6)
order by mailbox_id nulls last limit 1
