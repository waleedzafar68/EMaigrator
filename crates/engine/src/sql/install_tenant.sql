-- prepare install_tenant(uuid)
-- $1 the id of a new tenant. Only under an advisory lock: two starts would else make two.
with made as (insert into tenants (id, name) select $1, 'default' where not exists (select 1 from tenants) returning id)
select id from made union all select id from tenants limit 1
