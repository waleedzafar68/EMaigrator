-- prepare folder_dest(bigint, text)
-- $1 folder, $2 the destination's own id of the folder in which its copies lie.
update folders set dest_ref = $2 where id = $1
