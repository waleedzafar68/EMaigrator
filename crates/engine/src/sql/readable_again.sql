-- prepare readable_again(bigint, text[])
delete from ledger where folder_id = $1 and identity_key = any($2)
