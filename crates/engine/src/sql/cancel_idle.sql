-- prepare cancel_idle(uuid)
-- `died`: a worker held the mailbox and is gone. Its last progress can be older than its last row, see recount. Not `state = 'leased'`: free_lane may have
-- given the item back, and `lease_until` stays then. So a mailbox that was given back in order counts as one too.
with w as (
    update work set state = 'done', lease_token = null, lease_owner = null, lease_until = null from work old
    where old.id = work.id and work.job_id = $1 and work.kind <> 'email'
      and (work.state in ('ready','held') or (work.state = 'leased' and work.lease_until < now()))
    returning work.mailbox_id, old.lease_until is not null as died)
update mailboxes m set status = 'Cancelled', finished_at = now(), current_folder = null, msgs_per_min = 0, throttled_until = null
from w where m.id = w.mailbox_id and m.job_id = $1 and m.status in ('Pending','Running') returning m.id, w.died as "died!"
