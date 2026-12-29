-- prepare key_ids(uuid)
-- $1 job, or null for all. How the envelopes begin (version, length of the key id, key id), and how many passwords each beginning has.
select substring(sealed for 2 + get_byte(sealed, 1)) as "head!", count(*) as "passwords!"
from credentials where octet_length(sealed) > 2 and ($1::uuid is null or job_id = $1) group by 1
