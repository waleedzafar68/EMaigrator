-- prepare save_progress(uuid, int, int, int, int, int, jsonb, timestamptz)
update mailboxes set total = $2, migrated = $3, skipped = $4, failed = $5, msgs_per_min = $6, current_folder = $7, throttled_until = $8
where id = $1 and status = 'Running'
