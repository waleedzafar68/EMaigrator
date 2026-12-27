-- prepare drop_own_secret(uuid)
-- the password that the list of pairs has for the own account of the source connection: the one typed last wins
delete from credentials k using connections c, mailboxes m
where k.job_id = $1 and k.side = 'from' and c.job_id = k.job_id and c.side = k.side and m.id = k.mailbox_id
  and lower(m.source_account collate "C") = lower(c.settings->>'account' collate "C")
