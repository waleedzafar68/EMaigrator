-- prepare old_subjects(int)
update ledger set subject = null where subject is not null and updated_at < now() - make_interval(days => $1)
