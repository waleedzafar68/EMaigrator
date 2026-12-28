-- Run on an empty database:  psql -v ON_ERROR_STOP=1 -q -f contract_test.sql
\set ON_ERROR_STOP 1
\ir schema.sql
\ir statements.sql
create function pg_temp.ok(boolean, text) returns void language plpgsql as
$$ begin if $1 is not true then raise exception 'FAILED: %', $2; end if; raise notice 'ok  %', $2; end $$;
\t on
\pset format unaligned
\set T '''11111111-1111-4111-8111-111111111111'''
\set J '''22222222-2222-4222-8222-222222222222'''
\set M1 '''33333333-3333-4333-8333-333333333331'''
\set M2 '''33333333-3333-4333-8333-333333333332'''
\set A '''aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1'''
\set B '''bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1'''
insert into tenants (id, name) values (:T, 't');
insert into jobs (id, tenant_id, from_provider, to_provider, status) values (:J, :T, 'imap', 'graph', 'AwaitingApproval');
insert into mailboxes (id, job_id, position, source_account, dest_account) values
  (:M1, :J, 1, 'a@old.example', 'X@new.example'), (:M2, :J, 2, 'b@old.example', 'x@NEW.example');
insert into credentials (id, job_id, side, sealed) values (gen_random_uuid(), :J, 'from', '\x01'), (gen_random_uuid(), :J, 'to', '\x01');

-- secrets a run still needs
insert into connections (job_id, side, provider, auth, settings) values
  (:J, 'from', 'imap', 'ImapBasic', '{"kind":"workMail","region":"us-east-1","account":"A@old.example"}'),
  (:J, 'to', 'graph', 'GraphAppOAuth', '{"kind":"graph"}');
execute missing_secrets(:J, '{ImapBasic}', '{}') \gset q_
select pg_temp.ok(:'q_side' = 'from' and :'q_mailbox' = 'b@old.example', 'only the second mailbox needs its own password');
\set WM '''{"kind":"workMail","region":"us-east-1","account":"A@old.example"}'''
execute credential_for(:J, 'from', :M2, false, 'ImapBasic', :WM);
select pg_temp.ok(:ROW_COUNT = 0, 'a password of another mailbox is not lent');
execute credential_for(:J, 'to', :M2, true, 'GraphAppOAuth', '{"kind":"graph"}');
select pg_temp.ok(:ROW_COUNT = 1, 'one app secret opens every mailbox');
execute credential_for(:J, 'from', null, true, 'ImapBasic', '{"kind":"workMail","region":"eu-west-1","account":"A@old.example"}');
select pg_temp.ok(:ROW_COUNT = 0, 'a password is not given out for a connection that is not stored any more');
insert into credentials (id, job_id, side, mailbox_id, sealed) values (gen_random_uuid(), :J, 'from', :M2, '\x02');
execute missing_secrets(:J, '{ImapBasic}', '{}');
select pg_temp.ok(:ROW_COUNT = 0, 'nothing is missing once each mailbox has its password');
execute kept_secrets(:J) \gset s_
select pg_temp.ok(:ROW_COUNT = 1 and :'s_source' = 'b@old.example' and :'s_sealed' = '\x02', 'a new list of pairs keeps the password of the second mailbox, not the one of the connection');
update credentials set sealed = '\x026161' where mailbox_id = :M2;
execute own_secrets(:J, '{}');
select pg_temp.ok(:ROW_COUNT = 1, 'the second mailbox has a password of its own');
execute own_secrets(:J, '{"\\x026161"}');
select pg_temp.ok(:ROW_COUNT = 0, 'a password that no key fits does not count');
update credentials set sealed = '\x02' where mailbox_id = :M2;

-- the end of a scan: a code for each pair that failed
update mailboxes set error_code = 'imap:old' where id = :M1;
begin; update jobs set status = 'PreFlight', preflight_no = 2;
execute note_mailbox_errors(:J, array[:M1, :M2]::uuid[], array[null, 'imap:auth-failed'], 1);
select pg_temp.ok(:ROW_COUNT = 0, 'a scan that is out of date notes nothing');
execute note_mailbox_errors(:J, array[:M1, :M2]::uuid[], array[null, 'imap:auth-failed'], 2);
select pg_temp.ok((select error_code is null from mailboxes where id = :M1) and (select error_code = 'imap:auth-failed' from mailboxes where id = :M2), 'a scan notes the error of one mailbox and clears the one of the other');
update jobs set status = 'Draft'; update mailboxes set error_code = null;
execute note_mailbox_errors(:J, array[:M1, :M2]::uuid[], array[null, 'imap:auth-failed'], 2);
select pg_temp.ok(:ROW_COUNT = 0, 'a scan that was cancelled notes nothing');
update mailboxes set error_code = 'imap:old' where id = :M1;
execute forget_errors(:J);
select pg_temp.ok((select count(*) = 0 from mailboxes where error_code is not null), 'the next scan begins without the old errors');
rollback; update mailboxes set error_code = null;

-- start: only from an allowed status
begin; execute start_run(:J, 'migrate', '{Draft}'); rollback;
begin; execute start_run(:J, 'migrate', '{AwaitingApproval}') \gset r_
execute reset_mailboxes(:J); execute enqueue_run(:J, :r_run_no); commit;
select pg_temp.ok((select status = 'Running' and run_no = 1 from jobs), 'start_run starts once');
select pg_temp.ok((select count(distinct lane) = 1 from work), 'two pairs with one destination share a lane, letter case ignored');

-- claim: one per lane, fenced
execute claim(:A, 'w1', 60, null) \gset c_
select pg_temp.ok(:'c_kind' = 'mailbox', 'claim returns a mailbox');
execute claim(:B, 'w2', 60, null);
select pg_temp.ok((select count(*) = 1 from work where state = 'leased'), 'second item of the lane is not claimable');
execute fence(:'c_id', :A) \gset f_
select pg_temp.ok(:f_held = 1, 'fence holds for the owner');
update work set lease_until = now() - interval '1 second' where id = :'c_id';
update work set state = 'held' where id <> :'c_id';
execute claim(:B, 'w2', 60, null) \gset d_
select pg_temp.ok(:'d_id' = :'c_id' and :d_attempt = 2, 'expired lease is claimed again and counts an attempt');
execute heartbeat(:'c_id', :A, 60);
select pg_temp.ok((select lease_token = :B from work where id = :'c_id'), 'old token cannot renew');
execute made_progress(:'c_id', :B);
select pg_temp.ok((select attempt = 0 from work where id = :'c_id'), 'progress resets the attempts');

-- ledger
insert into folders (mailbox_id, source_path, native, dest_path) values (:'d_mailbox_id', '["INBOX","A/B"]', 'INBOX.A/B', '["Inbox","A_B"]');
select id as fid from folders \gset
execute seed(:'d_mailbox_id', :fid, 1, '{mid:1,mid:1,mid:2}', '{1,2,1}', '{9:1,9:2,9:3}', '{<1>,<1>,<2>}', '{10,10,20}', '{now,now,now}', '{null,null,null}');
execute seed(:'d_mailbox_id', :fid, 1, '{mid:1,mid:1,mid:2}', '{1,2,1}', '{9:1,9:2,9:3}', '{<1>,<1>,<2>}', '{10,10,20}', '{now,now,now}', '{null,null,null}');
select pg_temp.ok((select count(*) = 3 from ledger), 'two messages with one Message-ID in one folder keep two rows, seeding twice adds none');
select min(id) as l1, min(id)+1 as l2, max(id) as l3 from ledger \gset
execute begin_write(:l1) \gset w_
select pg_temp.ok(:w_attempts = 1, 'first write is not a repeat');
execute note_draft(:l1, 'draft-1', 'gmail:label-replaced');
execute begin_write(:l1) \gset w_
select pg_temp.ok(:w_attempts = 2 and :'w_dest_id' = 'draft-1', 'a row left in Writing is a repeat and knows its draft');
execute finish_row(:l1, 'Migrated', 'dest-1', null, 1);
execute finish_row(:l1, 'Failed', null, 'x', 1);
select pg_temp.ok((select status = 'Migrated' and dest_id = 'dest-1' and error_code = 'gmail:label-replaced' from ledger where id = :l1), 'a done row never changes, and it keeps the note of its draft');
execute finish_row(:l2, 'Failed', null, 'graph:413', 1);
execute counts(:'d_mailbox_id', 1) \gset n_
select pg_temp.ok(:n_total = 3 and :n_migrated = 1 and :n_failed = 1, 'counts of run 1');
execute seed(:'d_mailbox_id', :fid, 2, '{mid:1,mid:1}', '{1,2}', '{9:1,9:2}', '{<1>,<1>}', '{10,10}', '{now,now}', '{null,null}');
execute close_gone(:fid, 2);
execute counts(:'d_mailbox_id', 2) \gset n_
select pg_temp.ok(:n_total = 2 and :n_migrated = 0 and :n_skipped = 1 and :n_failed = 0, 'run 2: old success is skipped, failed row is open again, vanished row is in no count');
select pg_temp.ok((select status = 'Pending' from ledger where id = :l2), 'failed row is pending in run 2');
create temp table rows_1 as execute rows_of(:fid, '{mid:1,mid:2}');
select pg_temp.ok((select count(*) = 3 and array_agg(source_ref) filter (where gone) = '{9:3}' from rows_1), 'only the vanished message is gone, and not the one that arrived with a note');
begin; execute not_gone(:l1, 2, 'graph:404'); execute not_gone(:l2, 2, 'graph:404'); execute not_gone(:l3, 2, 'graph:404'); execute counts(:'d_mailbox_id', 2) \gset n_
select pg_temp.ok(:n_total = 3 and :n_failed = 1 and (select status = 'Failed' and error_code = 'graph:404' from ledger where id = :l3), 'a vanished message that the source still lists has failed, and only that one changes'); rollback;
execute seed(:'d_mailbox_id', :fid, 3, '{mid:2}', '{1}', '{9:7}', '{<2>}', '{20}', '{now}', '{null}');
select pg_temp.ok((select status = 'Pending' and run_no = 3 from ledger where id = :l3), 'a vanished message that comes back is copied');

-- a message that moved, at a source that keeps its id: 9:1 is copied, 9:2 was never written
begin; insert into folders (mailbox_id, source_path, native, dest_path) values (:'d_mailbox_id', '["New"]', 'New', '["New"]') returning id as nid \gset
execute moved_here(:'d_mailbox_id', :nid, 4, '{9:1,9:2}', '{mid:other,mid:1}');
select pg_temp.ok(:ROW_COUNT = 0 and (select moved_to is null from ledger where id = :l1), 'an id with another identity is another message');
execute moved_here(:'d_mailbox_id', :nid, 4, '{9:1,9:2}', '{mid:1,mid:1}') \gset v_
select pg_temp.ok(:'v_source_ref' = '9:1' and :'v_is_elsewhere' and (select folder_id = :fid and moved_to = :nid and status = 'Migrated' and run_no = 1 from ledger where id = :l1), 'a copied message keeps its row and its copy');
select pg_temp.ok((select status = 'Skipped' and error_code = 'engine:source-gone' and moved_to is null from ledger where id = :l2), 'one that nobody wrote is gone from its first folder, and new in the other one');
execute moved_refs(:'d_mailbox_id', '{9:1,9:2,9:8}') \gset v_
select pg_temp.ok(:'v_source_ref' = '9:1', 'the check knows what this run listed in another folder');
execute reopen_row(:l1, 4); execute begin_write(:l1);
select pg_temp.ok((select status = 'Writing' and dest_id is null and error_code is null from ledger where id = :l1), 'the note goes with the copy that is gone');
select pg_temp.ok((select copied_to = :nid from ledger where id = :l1), 'the new copy goes where the message is now');
execute moved_here(:'d_mailbox_id', :fid, 5, '{9:1}', '{mid:1}') \gset v_
select pg_temp.ok(not :'v_is_elsewhere' and (select moved_to is null and copied_to = :nid from ledger where id = :l1), 'a message that comes back has no mark');
update folders set role = 'drafts' where id = :fid;
execute moved_here(:'d_mailbox_id', :nid, 6, '{9:1}', '{mid:1}');
select pg_temp.ok(:ROW_COUNT = 0 and (select moved_to is null from ledger where id = :l1), 'a draft that was sent is another message'); rollback;

-- a destination that stores no key: a refused write leaves nothing there, and the ledger says where the copies lie and whose they are
begin; insert into ledger (mailbox_id, folder_id, run_no, identity_key, source_ref, dest_id) values (:'d_mailbox_id', :fid, 1, 'mid:4', '9:4', 'of-a-tool') returning id as l4 \gset
execute begin_write(:l4) \gset w_
update ledger set dest_id = 'note' where id = :l4;
execute write_refused(:l4);
select pg_temp.ok((select attempts = 0 and dest_id is null from ledger where id = :l4), 'a message that was only refused counts as never written');
execute begin_write(:l4) \gset w_
update ledger set dest_id = 'note' where id = :l4;
execute begin_write(:l4) \gset w_
execute write_refused(:l4);
select pg_temp.ok((select attempts = 1 and dest_id = 'note' from ledger where id = :l4), 'a refusal says nothing about the try before it');
execute finish_row(:l4, 'Migrated', 'dest-4', null, 1);
execute write_refused(:l4);
select pg_temp.ok((select attempts = 1 and dest_id = 'dest-4' from ledger where id = :l4), 'a refusal changes no row that is done'); rollback;
begin; insert into folders (mailbox_id, source_path, native, dest_path) values (:'d_mailbox_id', '["Old"]', 'Old', '["Old"]') returning id as kid \gset
insert into folders (mailbox_id, source_path, native, dest_path) values (:'d_mailbox_id', '["New"]', 'New', '["New"]') returning id as nid \gset
execute folder_dest(:kid, 'INBOX.Old');
execute save_folder(:'d_mailbox_id', '["Old"]', 'Old', 'none', '["Else"]') \gset v_
select pg_temp.ok(:'v_dest_ref' = 'INBOX.Old' and (select count(dest_ref) = 1 from folders), 'a folder that is listed again still knows where its copies lie');
execute seed(:'d_mailbox_id', :kid, 1, '{mid:1}', '{1}', '{9:8}', '{<1>}', '{10}', '{now}', '{null}');
update ledger set status = 'Migrated', attempts = 1, dest_id = '7:9:INBOX.Old' where folder_id = :kid;
create temp table there_1 as execute rows_elsewhere(:fid, array[:fid, :kid]);
select pg_temp.ok((select "is_merged!" and "lies_here!" from there_1), 'the message and its copy are in a folder that becomes one with this one');
update ledger set moved_to = :nid where folder_id = :kid;
create temp table there_2 as execute rows_elsewhere(:fid, array[:fid, :kid]);
select pg_temp.ok((select not "is_merged!" and "lies_here!" from there_2), 'a message that moved at the source leaves its copy where it is');
update ledger set copied_to = :nid where folder_id = :kid;
create temp table there_3 as execute rows_elsewhere(:fid, array[:fid, :kid]);
select pg_temp.ok((select not "is_merged!" and not "lies_here!" from there_3), 'a copy that was written again lies in the folder of that time');
create temp table taken as execute taken_ids(:l1);
select pg_temp.ok((select array_agg("dest_id!") = '{7:9:INBOX.Old}' from taken), 'the copy of another message is taken wherever it lies, and the own one is not');
execute taken_ids(:l2);
select pg_temp.ok(:ROW_COUNT = 2, 'the copies of both other messages with this identity are taken');
execute taken_ids(:l3);
select pg_temp.ok(:ROW_COUNT = 0, 'a copy of another identity is not taken');
update ledger set status = 'Failed' where folder_id = :kid;
execute taken_ids(:l1);
select pg_temp.ok(:ROW_COUNT = 0, 'a message that failed holds no copy');
create temp table twin_1 as execute has_open_twin(:l1);
select pg_temp.ok((select "is_there!" from twin_1), 'a message that failed after it was sent can have a copy that nobody knows');
update ledger set status = 'Skipped', error_code = 'engine:source-gone' where folder_id = :kid;
create temp table twin_4 as execute has_open_twin(:l1);
select pg_temp.ok((select "is_there!" from twin_4), 'so can one that left the old mailbox after it was sent');
create temp table twin_5 as execute has_open_twin(:l3);
select pg_temp.ok((select not "is_there!" from twin_5), 'a message with another identity says nothing');
update ledger set attempts = 0 where folder_id = :kid;
create temp table twin_2 as execute has_open_twin(:l1);
select pg_temp.ok((select not "is_there!" from twin_2), 'a message that was never sent has none');
update ledger set status = 'Migrated', attempts = 1 where folder_id = :kid;
create temp table twin_3 as execute has_open_twin(:l1);
select pg_temp.ok((select not "is_there!" from twin_3), 'the copy of a message that is done is known');
update folders set mailbox_id = (select id from mailboxes where id <> :'d_mailbox_id') where id = :kid;
execute taken_ids(:l1);
select pg_temp.ok(:ROW_COUNT = 0, 'a copy in another mailbox is not taken');
update ledger set status = 'Failed' where folder_id = :kid;
create temp table twin_6 as execute has_open_twin(:l1);
select pg_temp.ok((select not "is_there!" from twin_6), 'and a message that failed in another mailbox is no twin'); rollback;

-- numbers of equal messages (CONTRACTS section 3): 9:4 and 9:5 are copied, 9:4 leaves the source, 9:6 is new
insert into folders (mailbox_id, source_path, native, dest_path) values (:'d_mailbox_id', '["Twins"]', 'Twins', '["Twins"]');
select id as tid from folders where native = 'Twins' \gset
execute seed(:'d_mailbox_id', :tid, 1, '{mid:t,mid:t}', '{1,2}', '{9:4,9:5}', '{<t>,<t>}', '{10,10}', '{now,now}', '{null,null}');
update ledger set status = 'Migrated', dest_id = 'dest-' || occurrence where folder_id = :tid;
begin; execute seed(:'d_mailbox_id', :tid, 2, '{mid:t,mid:t}', '{1,2}', '{9:5,9:6}', '{<t>,<t>}', '{10,99}', '{now,now}', '{null,null}');
select pg_temp.ok((select count(*) = 0 from ledger where folder_id = :tid and status = 'Pending'), 'numbers counted anew hide the new message: the caller must not do it'); rollback;
execute seed(:'d_mailbox_id', :tid, 2, '{mid:t,mid:t}', '{2,3}', '{9:5,9:6}', '{<t>,<t>}', '{10,99}', '{now,now}', '{null,null}');
select pg_temp.ok((select count(*) = 1 and min(source_ref) = '9:6' from ledger where folder_id = :tid and status = 'Pending'), 'a number that stays with its message leaves the new one open');

-- reopen: only a row that is not open
select id as o1 from ledger where folder_id = :tid and status = 'Pending' \gset
execute begin_write(:o1); execute note_draft(:o1, 'draft-9', null); execute reopen_row(:o1, 2);
select pg_temp.ok((select status = 'Writing' and dest_id = 'draft-9' from ledger where id = :o1), 'reopening an open row does not forget its draft');
select id as o2 from ledger where folder_id = :tid and occurrence = 2 \gset
execute reopen_row(:o2, 2);
select pg_temp.ok((select status = 'Pending' and dest_id is null from ledger where id = :o2), 'a done row can be reopened');
delete from folders where id = :tid;

-- pause, release, resume
begin; execute lock_job(:J); execute pause(:J); execute hold(:J); commit;
execute release(:'d_id', :B);
select pg_temp.ok((select state = 'held' and attempt = 0 from work where id = :'d_id'), 'release after pause parks the item');
select pg_temp.ok((select lease_until is not null and lease_token is null from work where id = :'d_id'), 'an item that was given back still says when it was last held');
insert into work (id, kind, lane, job_id, run_no, max_attempts, state, lease_token, lease_owner, lease_until) values (gen_random_uuid(), 'email', 'probe', :J, 1, 5, 'leased', :A, 'w1', now() + interval '1 minute') returning id as p_id \gset
execute release(:'p_id', :A);
select pg_temp.ok((select state = 'ready' from work where id = :'p_id'), 'a mail that is given back during a pause is not parked');
delete from work where id = :'p_id';
execute claim(:A, 'w1', 60, null);
select pg_temp.ok((select count(*) = 0 from work where state = 'leased'), 'nothing is claimable while paused');
begin; execute lock_job(:J); execute resume(:J); execute unhold(:J); commit;
execute claim(:A, 'w1', 60, null) \gset e_
select pg_temp.ok(:'e_kind' = 'mailbox', 'resume makes it claimable');

-- finish: job ends with the last mailbox, secrets go in the same transaction, one mail per run
begin; execute lock_job(:J); execute fence(:'e_id', :A); execute finish_mailbox(:'e_mailbox_id', 'Completed', null); execute complete(:'e_id', :A); execute finish_job(:J); commit;
select pg_temp.ok((select status = 'Running' from jobs), 'job stays open while a mailbox is open');
execute claim(:B, 'w2', 60, null) \gset g_
begin; execute lock_job(:J); execute finish_mailbox(:'g_mailbox_id', 'Failed', 'imap:auth-failed'); execute complete(:'g_id', :B);
execute finish_job(:J) \gset h_
execute drop_secrets(:J); execute finish_email(:J, 1, :'h_status'); execute finish_email(:J, 1, :'h_status'); commit;
select pg_temp.ok((select status = 'Partial' and finished_at is not null from jobs), 'one failed of two is Partial');
select pg_temp.ok((select count(*) = 0 from credentials), 'secrets are gone with the end of the job');
select pg_temp.ok((select count(*) = 1 from work where kind = 'email' and priority = -10), 'one mail for one run');
insert into work (id, kind, lane, job_id, mailbox_id, run_no, max_attempts, priority) values (gen_random_uuid(), 'mailbox', 'probe', :J, :M1, 1, 300, -99);
execute is_leased(:J) \gset l_
select pg_temp.ok(:'l_exists', 'a run of one job waits for the first try of its mail');
execute claim(:B, 'w2', 60, null) \gset n_
select pg_temp.ok(:'n_kind' = 'mailbox', 'the place of a mailbox takes no mail');
update work set state = 'ready', lease_token = null, lease_until = null, lease_owner = null, attempt = 0 where lane = 'probe';
execute claim_small(:A, 'w1', 60, false);
select pg_temp.ok(:ROW_COUNT = 0, 'claim_small leaves the mail when it is told to');
execute claim_small(:A, 'w1', 60, true) \gset m_
select pg_temp.ok(:'m_kind' = 'email', 'claim_small takes the mail and leaves the mailbox');
execute claim_small(:B, 'w1', 60, true);
select pg_temp.ok(:ROW_COUNT = 0, 'claim_small never takes a mailbox');
delete from work where lane = 'probe';

-- a renewed secret of a finished job: kept for a day
insert into credentials (id, job_id, side, sealed, created_at) values (gen_random_uuid(), :J, 'from', '\x03', now() + interval '1 second');
execute old_secrets;
select pg_temp.ok((select count(*) = 1 from credentials), 'a renewed secret waits for its run');
update jobs set finished_at = now() - interval '3 days'; update credentials set created_at = now() - interval '2 days';
execute old_secrets;
select pg_temp.ok((select count(*) = 0 from credentials), 'a renewed secret that no run used is deleted after a day');
execute complete(:'m_id', :A);

-- secrets of a job that was left alone
insert into jobs (id, tenant_id, status) values ('22222222-2222-4222-8222-222222222223', :T, 'Draft'), ('22222222-2222-4222-8222-222222222224', :T, 'Paused'), ('22222222-2222-4222-8222-222222222225', :T, 'Paused');
update jobs set paused_at = now() - interval '31 days' where id = '22222222-2222-4222-8222-222222222224';
update jobs set paused_at = now() - interval '1 day' where id = '22222222-2222-4222-8222-222222222225';
insert into credentials (id, job_id, side, sealed, created_at) select gen_random_uuid(), id, 'from', '\x04', now() - interval '31 days' from jobs where status in ('Draft','Paused');
execute old_secrets;
select pg_temp.ok((select count(*) = 1 and min(job_id::text) like '%225' from credentials), 'a draft and a job paused for 30 days lose their secrets, a job paused yesterday keeps them');
delete from jobs where status in ('Draft','Paused');

-- secrets of a scan or a run whose program was killed
insert into jobs (id, tenant_id, status) values ('22222222-2222-4222-8222-222222222226', :T, 'PreFlight'), ('22222222-2222-4222-8222-222222222227', :T, 'Running'), ('22222222-2222-4222-8222-222222222228', :T, 'Running'), ('22222222-2222-4222-8222-222222222229', :T, 'Running');
insert into credentials (id, job_id, side, sealed, created_at) select gen_random_uuid(), id, 'from', '\x05', now() - interval '40 days' from jobs where id::text like '%22_' and status in ('PreFlight','Running');
insert into work (id, kind, lane, job_id, run_no, max_attempts, run_at, lease_until) select gen_random_uuid(), 'preflight', id::text, id, 1, 3,
    case when id::text like '%229' then now() else now() - interval '40 days' end, case when id::text like '%228' then now() - interval '1 day' else now() - interval '31 days' end
    from jobs where id::text like '%22_' and status in ('PreFlight','Running');
execute old_secrets;
select pg_temp.ok((select array_agg(right(job_id::text, 3) order by job_id) = '{228,229}' from credentials), 'a scan and a run that nobody worked on for 30 days lose their secrets, one held yesterday or due now keeps them');
delete from jobs where id::text like '%22_' and status in ('PreFlight','Running');

-- re-run, then cancel with one leased and one idle mailbox
begin; execute start_run(:J, 'migrate', '{Completed,Partial,Failed,Cancelled}') \gset r_
execute reset_mailboxes(:J); execute enqueue_run(:J, :r_run_no); commit;
execute claim(:A, 'w1', 60, :J) \gset k_
update mailboxes set status = 'Running', msgs_per_min = 40, current_folder = '["Inbox"]', throttled_until = now();
begin; execute lock_job(:J); execute cancel(:J); execute cancel_idle(:J); execute finish_job(:J); commit;
select pg_temp.ok((select count(*) = 1 from mailboxes where status = 'Cancelled' and msgs_per_min = 0 and current_folder is null and throttled_until is null), 'a mailbox without a worker is cancelled and shows no old progress');
execute heartbeat(:'k_id', :A, 60) \gset k_
select pg_temp.ok(:'k_desired_state' = 'cancel', 'the heartbeat tells the worker about the cancel');
select pg_temp.ok((select status = 'Running' and desired_state = 'cancel' from jobs), 'cancel waits for the leased mailbox');
begin; execute lock_job(:J); execute finish_mailbox(:'k_mailbox_id', 'Cancelled', null); execute complete(:'k_id', :A); execute finish_job(:J); commit;
select pg_temp.ok((select status = 'Cancelled' from jobs), 'the leased mailbox closes the cancelled job');

-- a run on the command line must not wait for the dead run of another job
insert into jobs (id, tenant_id, to_provider, status) values ('22222222-2222-4222-8222-222222222226', :T, 'graph', 'Running');
insert into mailboxes (id, job_id, position, source_account, dest_account) values ('33333333-3333-4333-8333-333333333336', '22222222-2222-4222-8222-222222222226', 1, 'c@old.example', 'x@new.example');
insert into work (id, kind, lane, job_id, mailbox_id, run_no, max_attempts, state, lease_token, lease_until)
select gen_random_uuid(), 'mailbox', 'one-lane', '22222222-2222-4222-8222-222222222226', '33333333-3333-4333-8333-333333333336', 1, 300, 'leased', gen_random_uuid(), now() - interval '1 hour';
insert into work (id, kind, lane, job_id, mailbox_id, run_no, max_attempts) values (gen_random_uuid(), 'mailbox', 'one-lane', :J, :M1, 1, 300);
execute claim(:A, 'w1', 60, :J);
select pg_temp.ok(:ROW_COUNT = 0, 'an expired item of another job blocks the lane');
execute free_lane(:J); execute claim(:A, 'w1', 60, :J);
select pg_temp.ok(:ROW_COUNT = 1, 'free_lane opens it');
delete from work where lane = 'one-lane'; delete from jobs where id = '22222222-2222-4222-8222-222222222226';

-- worker that dies for good
begin; execute start_run(:J, 'migrate', '{Cancelled}') \gset r_
execute reset_mailboxes(:J); execute enqueue_run(:J, :r_run_no); commit;
update work set attempt = 999 where state = 'ready' and kind = 'mailbox';
execute claim(:A, 'w1', 60, null);
update work set lease_until = now() - interval '1 second' where state = 'leased';
execute claim(:B, 'w2', 60, null);
select pg_temp.ok((select count(*) = 0 from work where lease_token = :B), 'the lane of a worker that died on its last attempt is blocked until bury runs');
execute bury;
execute claim(:B, 'w2', 60, null) \gset z_
select pg_temp.ok(:'z_kind' = 'mailbox', 'bury frees the lane');
select pg_temp.ok((select count(*) = 1 from work where state = 'dead'), 'an item that used all attempts is buried');

-- delete my data
update mailboxes set status = 'Failed', finished_at = now() where job_id = :J;
execute finish_job(:J);
update jobs set include_folders = '[["Secret project"]]';
execute delete_data(:J);
select pg_temp.ok((select (select count(*) from ledger) + (select count(*) from folders) = 0 and (select count(*) from mailboxes) = 2 and (select include_folders = '[]' from jobs)), 'delete data removes the ledger and the folder names, and keeps the counts');
execute start_run(:J, 'migrate', '{Completed,Partial,Failed,Cancelled}');
select pg_temp.ok((select status = 'Failed' from jobs), 'a job without its ledger can never run again');

-- cancelled before the first run
update jobs set status = 'AwaitingApproval', run_no = 0, data_deleted_at = null, desired_state = 'run', keep_secrets_until = now() + interval '1 day'; update mailboxes set status = 'Pending', finished_at = null;
insert into credentials (id, job_id, side, sealed) values (gen_random_uuid(), :J, 'to', '\x04');
begin; execute lock_job(:J); execute cancel(:J); execute cancel_unstarted(:J); execute drop_secrets(:J); commit;
select pg_temp.ok((select count(*) = 0 from credentials), 'a job that never ran keeps no secret, also with a keep date');
select pg_temp.ok((select status = 'Cancelled' from jobs) and (select count(*) = 2 from mailboxes where status = 'Cancelled'), 'a cancel before the approval closes every mailbox');
execute start_run(:J, 'migrate', '{Completed,Partial,Failed,Cancelled}');
select pg_temp.ok((select status = 'Cancelled' from jobs), 'a job that was never approved cannot be run again');

-- constraints
do $$ begin insert into tenants values ('00000000-0000-0000-0000-000000000000','x'); raise exception 'nil tenant accepted'; exception when check_violation then raise notice 'ok  nil tenant is refused'; end $$;
do $$ begin insert into mailboxes (id, job_id, position, source_account, dest_account) select gen_random_uuid(), id, 9, 'A@OLD.example', 'z' from jobs; raise exception 'double source accepted'; exception when unique_violation then raise notice 'ok  one source twice in a job is refused'; end $$;
delete from jobs;
select pg_temp.ok((select (select count(*) from ledger) + (select count(*) from work) + (select count(*) from mailboxes) + (select count(*) from folders) = 0), 'deleting a job leaves nothing behind');
