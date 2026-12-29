-- prepare old_attempts
-- Waits for no row, as old_sessions.
delete from auth_attempts where key in (
  select key from auth_attempts where window_start < now() - interval '1 day' for update skip locked)
