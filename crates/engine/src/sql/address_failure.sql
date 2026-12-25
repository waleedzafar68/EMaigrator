-- prepare address_failure(text)
insert into auth_attempts as a (key, failures) values ($1, 1)
on conflict (key) do update set
  failures     = case when a.window_start <= now() - interval '1 minute' then 1 else a.failures + 1 end,
  window_start = case when a.window_start <= now() - interval '1 minute' then now() else a.window_start end
returning failures, window_start + interval '1 minute' - now() as retry_after
