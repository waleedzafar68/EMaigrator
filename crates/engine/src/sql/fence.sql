-- prepare fence(uuid, uuid)
-- first statement of every transaction that writes ledger, folders or mailboxes. 0 rows: lease lost.
select 1 as held from work where id = $1 and lease_token = $2 for share
