-- prepare account_failure(text, int)
-- $2 the failures that lock the key. A lock and a window last 15 minutes.
insert into auth_attempts as a (key, failures) values ($1, 1)
on conflict (key) do update set
  failures     = case when coalesce(a.locked_until, a.window_start + interval '15 minutes') <= now() then 1 else a.failures + 1 end,
  window_start = case when coalesce(a.locked_until, a.window_start + interval '15 minutes') <= now() then now() else a.window_start end,
  locked_until = case when coalesce(a.locked_until, a.window_start + interval '15 minutes') <= now() then null
                      when a.locked_until is null and a.failures + 1 >= $2 then now() + interval '15 minutes'
                      else a.locked_until end
returning failures
