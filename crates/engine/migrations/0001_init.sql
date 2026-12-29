-- FROZEN. Becomes crates/engine/migrations/0001_init.sql word for word.
-- PostgreSQL 16 or later. Ids are UUIDv7 made by the application, unless "identity" is stated.
-- Rule: no column may hold a message body, a plain secret or a raw provider error text.

create table tenants (
    id         uuid primary key check (id <> '00000000-0000-0000-0000-000000000000'),
    name       text not null check (char_length(name) between 1 and 256),
    created_at timestamptz not null default now()
);

create table users (
    id            uuid primary key,
    tenant_id     uuid not null references tenants on delete cascade,
    email         text not null check (email = lower(email collate "C")),
    password_hash text not null,                       -- argon2id PHC string
    is_admin      boolean not null default false,
    created_at    timestamptz not null default now(),
    unique (email)
);

create table sessions (
    token_hash   bytea primary key check (octet_length(token_hash) = 32),   -- sha256 of the cookie value
    user_id      uuid not null references users on delete cascade,
    created_at   timestamptz not null default now(),
    last_seen_at timestamptz not null default now(),
    expires_at   timestamptz not null                  -- hard limit, never moved
);
create index sessions_user on sessions (user_id);

create table one_time_codes (                          -- first-run setup, invite, password reset
    code_hash  bytea primary key check (octet_length(code_hash) = 32),
    kind       text not null check (kind in ('setup','invite','reset')),
    tenant_id  uuid references tenants on delete cascade,
    user_id    uuid references users on delete cascade,
    email      text check (email = lower(email collate "C")),
    expires_at timestamptz not null,
    used_at    timestamptz,
    created_at timestamptz not null default now(),
    check ((kind = 'setup'  and tenant_id is null     and user_id is null)
        or (kind = 'invite' and tenant_id is not null and email is not null)
        or (kind = 'reset'  and user_id is not null))
);
create unique index one_setup_code on one_time_codes (kind) where kind = 'setup';

create table auth_attempts (                           -- key: 'ip:<address>', 'account:<sha256 hex>:<address>' or 'account:<sha256 hex>'. IPv6: the first 48 bits
    key          text primary key,
    window_start timestamptz not null default now(),
    failures     int not null default 0,
    locked_until timestamptz
);

create table jobs (
    id              uuid primary key,
    tenant_id       uuid not null references tenants on delete cascade,
    created_by      uuid references users on delete set null,
    status          text not null default 'Draft' check (status in
                    ('Draft','PreFlight','AwaitingApproval','Running','Paused','Completed','Partial','Failed','Cancelled')),
    mode            text not null default 'migrate' check (mode in ('migrate','reconcile')),
    desired_state   text not null default 'run' check (desired_state in ('run','pause','cancel')),
    run_no          int  not null default 0,
    from_provider   text check (from_provider in ('imap','graph','gmail')),
    to_provider     text check (to_provider in ('imap','graph','gmail')),
    is_batch        boolean not null default false,
    wizard_step     int not null default 1,
    include_folders jsonb not null default '[]' check (jsonb_typeof(include_folders) = 'array'),
    exclude_folders jsonb not null default '[]' check (jsonb_typeof(exclude_folders) = 'array'),
    since           timestamptz,
    before          timestamptz,
    store_subjects  boolean not null default false,
    keep_secrets_until timestamptz,                    -- null: secrets go when the job ends
    preflight_no    int not null default 0,            -- goes up on each scan; a late result of an old scan is dropped
    plan            jsonb,                             -- api.ts PreflightPlan without "scanning"
    error_code      text,
    version         bigint not null default 1,         -- goes up on every visible change; the event stream compares it
    created_at      timestamptz not null default now(),
    started_at      timestamptz,
    finished_at     timestamptz,
    paused_at       timestamptz,                       -- last pause; retention deletes the secrets of a job paused for 30 days
    data_deleted_at timestamptz,                       -- ledger is gone: this job can never run again
    check (since is null or before is null or since < before)
);
create index jobs_tenant on jobs (tenant_id, id);

create table mailboxes (
    id             uuid primary key,
    job_id         uuid not null references jobs on delete cascade,
    position       int  not null,
    source_account text not null,
    dest_account   text not null,
    status         text not null default 'Pending' check (status in
                   ('Pending','Running','Completed','Partial','Failed','Cancelled')),
    enumerated_run int,                                -- = jobs.run_no when every folder of this run is listed
    total          int not null default 0,
    migrated       int not null default 0,
    skipped        int not null default 0,
    failed         int not null default 0,
    msgs_per_min   int not null default 0,
    current_folder jsonb,
    throttled_until timestamptz,
    error_code     text,
    started_at     timestamptz,
    finished_at    timestamptz,
    unique (job_id, position)
);
create unique index mailboxes_one_source on mailboxes (job_id, lower(source_account collate "C"));

create table connections (
    job_id    uuid not null references jobs on delete cascade,
    side      text not null check (side in ('from','to')),
    provider  text not null check (provider in ('imap','graph','gmail')),
    auth      text not null check (auth in ('ImapBasic','GraphAppOAuth','GmailServiceAccountDwd','WorkMailImpersonation')),
    settings  jsonb not null,                          -- validated ConnectionSpec, never a secret
    tested_at timestamptz,
    test_ok   boolean,
    test_code text,
    primary key (job_id, side)
);

create table credentials (
    id         uuid primary key,
    job_id     uuid not null references jobs on delete cascade,
    side       text not null check (side in ('from','to')),
    mailbox_id uuid references mailboxes on delete cascade,    -- null: used for every mailbox of the job
    sealed     bytea not null,                         -- envelope v1: version, key id, wrapped data key, nonce, AES-256-GCM ciphertext with its tag
    created_at timestamptz not null default now(),
    unique nulls not distinct (job_id, side, mailbox_id)
);
create index credentials_mailbox on credentials (mailbox_id);   -- for the cascade from mailboxes

create table folders (
    id             bigint generated always as identity primary key,
    mailbox_id     uuid not null references mailboxes on delete cascade,
    source_path    jsonb not null check (jsonb_typeof(source_path) = 'array'),   -- list of segments
    native         text not null,                      -- the server's own name or id
    role           text not null default 'none',
    dest_path      jsonb not null check (jsonb_typeof(dest_path) = 'array'),
    dest_ref       text,                               -- the destination's own id of the folder; written and read from 09.3 on
    error_code     text,                               -- the source refused to list this folder in this run; cleared when a run starts to list
    enumerated_run int,
    reconciled_run int,
    verified_run   int,
    verified_at    timestamptz,                        -- when the three numbers were counted; a check that goes on later counts old ones again
    source_count   int,                                -- counted at the source by the verify pass
    dest_found     int,                                -- of our ledger rows, how many the destination still has
    dest_missing   int,
    backfilled     int not null default 0,
    unique (mailbox_id, source_path)
);

create table folder_fixes (                            -- what the user approved, one row per folder and action
    mailbox_id  uuid not null references mailboxes on delete cascade,
    source_path jsonb not null,
    action      text not null check (action in ('FlattenFolder','SanitizeFolderName','RenameFolder','MergeFolder')),
    new_name    text,
    primary key (mailbox_id, source_path, action),
    check ((action = 'RenameFolder') = (new_name is not null))
);

create table ledger (
    id           bigint generated always as identity primary key,
    mailbox_id   uuid   not null references mailboxes on delete cascade,
    folder_id    bigint not null references folders on delete cascade, -- the first folder: the key on the copy is made with it
    moved_to     bigint references folders on delete cascade,          -- the folder in which the source has the message now, when it is not folder_id
    copied_to    bigint references folders on delete cascade,          -- the folder with which the copy was written, when it is not folder_id
    identity_key text   not null check (octet_length(identity_key) <= 520),
    occurrence   int    not null default 1 check (occurrence >= 1),
    source_ref   text   not null check (octet_length(source_ref) <= 1024),
    message_id   text   check (octet_length(message_id) <= 998),
    status       text   not null default 'Pending' check (status in ('Pending','Writing','Migrated','Skipped','Failed')),
    dest_id      text,
    attempts     int    not null default 0,            -- writes ever started, see begin_write; less those of write_refused
    run_no       int    not null,                      -- run that last changed the row
    error_code   text,
    size_bytes   bigint,
    message_date timestamptz,
    subject      text,                                 -- only when jobs.store_subjects, cleared after retention.log_days
    updated_at   timestamptz not null default now(),
    unique (folder_id, identity_key, occurrence)
);
create index ledger_open   on ledger (mailbox_id, id) where status in ('Pending','Writing');
create index ledger_failed on ledger (mailbox_id, id) where status = 'Failed';
create index ledger_notes  on ledger (mailbox_id, error_code) where status = 'Migrated' and error_code is not null;   -- few or none, and the results count them
create index ledger_page   on ledger (mailbox_id, id);
create index ledger_source on ledger (mailbox_id, source_ref);
create index ledger_moved  on ledger (moved_to) where moved_to is not null;
create index ledger_copied on ledger (copied_to) where copied_to is not null;   -- for the cascade from folders

create table work (
    id           uuid primary key,
    kind         text not null check (kind in ('mailbox','preflight','email')),
    lane         text not null,                        -- one leased item per lane. All mailboxes that copy into one destination account share a lane
    job_id       uuid not null references jobs on delete cascade,
    mailbox_id   uuid references mailboxes on delete cascade,
    run_no       int  not null,
    state        text not null default 'ready' check (state in ('ready','held','leased','done','dead')),
    priority     int  not null default 0,
    run_at       timestamptz not null default now(),
    attempt      int  not null default 0,
    max_attempts int  not null,
    failing_since timestamptz,                         -- the first failure in a row. Without the time in which nobody tried
    lease_token  uuid,
    lease_owner  text,
    lease_until  timestamptz,
    last_error   text,
    created_at   timestamptz not null default now(),
    check ((state = 'leased') = (lease_token is not null)),
    check ((kind = 'mailbox') = (mailbox_id is not null))
);
create index work_ready  on work (priority, run_at) where state = 'ready';
create index work_leased on work (lease_until)      where state = 'leased';
create index work_job    on work (job_id);
create index work_mailbox on work (mailbox_id);                 -- for the cascade from mailboxes
create unique index work_one_per_lane on work (lane) where state = 'leased';
create unique index work_one_open_mailbox on work (mailbox_id) where kind = 'mailbox' and state in ('ready','held','leased');

create table job_emails (                              -- one finish mail per run
    job_id   uuid not null references jobs on delete cascade,
    run_no   int  not null,
    status   text not null,
    sent_at  timestamptz,
    primary key (job_id, run_no)
);
