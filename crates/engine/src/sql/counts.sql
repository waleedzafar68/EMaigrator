-- prepare counts(uuid, int)
-- $1 mailbox, $2 run. "skipped" holds rows done in earlier runs. A message that vanished before its copy is in no count.
select count(*)::int as total,
       (count(*) filter (where status = 'Migrated' and run_no = $2))::int as migrated,
       (count(*) filter (where status = 'Skipped' or (status = 'Migrated' and run_no < $2)))::int as skipped,
       (count(*) filter (where status = 'Failed'))::int as failed
from ledger where mailbox_id = $1 and error_code is distinct from 'engine:source-gone'
