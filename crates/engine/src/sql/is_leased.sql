-- prepare is_leased(uuid)
-- $1 job. A run of one job returns only when nobody works on it any more and its mail had a first try.
select exists (select 1 from work where job_id = $1 and (state = 'leased' or (kind = 'email' and state = 'ready' and run_at <= now())))
