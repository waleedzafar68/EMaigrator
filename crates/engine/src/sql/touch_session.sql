-- prepare touch_session(bytea)
-- No row when the session has ended. Moves last_seen_at at most once a minute.
with open as (
  select s.token_hash, s.last_seen_at, u.id, u.tenant_id, u.email, u.is_admin
  from sessions s join users u on u.id = s.user_id
  where s.token_hash = $1 and s.expires_at > now() and s.last_seen_at > now() - interval '60 minutes'
), moved as (
  update sessions s set last_seen_at = now() from open
  where s.token_hash = open.token_hash and open.last_seen_at < now() - interval '1 minute'
)
select id, tenant_id, email, is_admin from open
