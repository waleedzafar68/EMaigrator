-- prepare old_codes
-- Codes that were used or ran out more than a day ago. Waits for no row, as old_sessions.
delete from one_time_codes where code_hash in (
  select code_hash from one_time_codes
  where least(used_at, expires_at) < now() - interval '1 day' for update skip locked)
