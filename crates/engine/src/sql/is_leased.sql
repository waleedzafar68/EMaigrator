-- prepare is_leased(uuid)
-- $1 job. A run of one job returns only when nobody works on it any more.
select exists (select 1 from work where job_id = $1 and state = 'leased')
