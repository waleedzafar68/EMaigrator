-- prepare lane_is_held(uuid)
-- $1 job. A worker holds the destination mailbox of an item that this job still has to do.
select exists (select 1 from work w join work b on b.lane = w.lane
  where w.job_id = $1 and w.state in ('ready','leased') and b.state = 'leased' and b.lease_until > now()) as held
