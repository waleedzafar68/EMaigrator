-- prepare old_secrets
-- retention loop. Not those of a job that another transaction holds: it may be starting. A kept secret after its date, a renewed one that no run used within a day, and those of a job left alone for 30 days. A scan or a run counts as left alone when nothing of it was held or due since: its program was killed.
delete from credentials where id in (select c.id from credentials c join jobs j on j.id = c.job_id where
      (j.status in ('Completed','Partial','Failed','Cancelled') and coalesce(j.keep_secrets_until, now()) <= now()
       and (c.created_at <= j.finished_at or c.created_at < now() - interval '24 hours'))
   or (j.status in ('Draft','AwaitingApproval') and c.created_at < now() - interval '30 days')
   or (j.status = 'Paused' and j.paused_at < now() - interval '30 days')
   or (j.status in ('PreFlight','Running') and c.created_at < now() - interval '30 days'
       and not exists (select 1 from work w where w.job_id = j.id and greatest(w.run_at, w.lease_until) > now() - interval '30 days'))
   for update of j, c skip locked)
