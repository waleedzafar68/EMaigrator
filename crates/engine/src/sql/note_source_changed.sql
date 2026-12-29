-- prepare note_source_changed(uuid)
update mailboxes set error_code = 'engine:source-changed' where id = $1 and status = 'Running'
