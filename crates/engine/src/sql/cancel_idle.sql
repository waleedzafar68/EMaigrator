-- prepare cancel_idle(uuid)
with w as (
    update work set state = 'done', lease_token = null, lease_owner = null, lease_until = null
    where job_id = $1 and (state in ('ready','held') or (state = 'leased' and lease_until < now())) and kind <> 'email'
    returning mailbox_id)
update mailboxes set status = 'Cancelled', finished_at = now(), current_folder = null, msgs_per_min = 0, throttled_until = null
where job_id = $1 and status in ('Pending','Running') and id in (select mailbox_id from w)
