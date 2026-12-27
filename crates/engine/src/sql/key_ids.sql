-- prepare key_ids
-- The key ids in the envelopes, and how many passwords each one has: byte 2 is the length, then comes the id.
select substring(sealed from 3 for get_byte(sealed, 1)) as "id!", count(*) as "passwords!"
from credentials where octet_length(sealed) > 2 group by 1
