-- prepare old_subjects(int)
-- Skips a row that a run holds: it takes it in its next round, and the two never wait for each other.
update ledger set subject = null where id in (
    select id from ledger where subject is not null and updated_at < now() - make_interval(days => $1)
    for update skip locked)
