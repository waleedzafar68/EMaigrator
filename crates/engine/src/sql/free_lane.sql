-- prepare free_lane(uuid)
-- $1 job. Before each claim for one job: nobody else may be there to claim the expired item of another job in the same lane.
with gone as materialized (
    select b.id from work b
    where b.job_id <> $1 and b.state = 'leased' and b.lease_until < now() and b.attempt < b.max_attempts
      and exists (select 1 from work w where w.job_id = $1 and w.lane = b.lane and w.state = 'ready')
    for update skip locked)
update work b set state = case when j.desired_state = 'pause' then 'held' else 'ready' end,
    lease_token = null, lease_owner = null, lease_until = null
from jobs j, gone where b.id = gone.id and j.id = b.job_id
