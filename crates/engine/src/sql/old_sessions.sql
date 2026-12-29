-- prepare old_sessions
-- Waits for no row: a reset deletes the same rows in another order.
delete from sessions where token_hash in (
  select token_hash from sessions
  where expires_at <= now() or last_seen_at <= now() - interval '60 minutes' for update skip locked)
