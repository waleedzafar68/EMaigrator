#![allow(dead_code, clippy::unwrap_used)]
//! What the database tests of this crate share.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex, MutexGuard},
};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use emaigrator_connectors::{ConnectionSpec, ConnectorFactory, Endpoint, ImapTls};
use emaigrator_core::{
    Access, Account, AttachmentMeta, Attachments, Attempt, AuthMethod, DatabaseSettings, DestEntry,
    DestId, EngineSettings, ErrorClass, ErrorCode, Flags, Folder, FolderPath, IdentityFields,
    IdentityKey, Issue, ItemKind, JobStatus, ListItem, ListQuery, MailDestination, MailError,
    MailSource, MessageMeta, MigrationKey, Opened, Part, Plan, Probe, ProviderId, RawMessage,
    RetentionSettings, SecretMode, SecretSettings, Side, SourceCaps, SourceRef, TenantId,
    WriteJournal, WriteRequest, Written, known_role, lower, mime,
};
use emaigrator_engine::{
    Engine, KeyWrapper, LEASE, NewConnection, Pair, Scope, SecretError, Store, Timing, control,
    key_wrapper, queue, secrets::credential_for,
};
use emaigrator_testkit::{database, message};
use futures_util::{
    StreamExt,
    stream::{self, BoxStream},
};
use secrecy::ExposeSecret;
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use time::{Duration, OffsetDateTime};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Bytes `00` to `1F`. A published test key.
pub const TEST_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

pub fn secret_settings(master: Option<&str>, previous: &[&str]) -> SecretSettings {
    SecretSettings {
        mode: SecretMode::LocalKey,
        master_key: master.map(Into::into),
        previous_keys: previous.iter().map(|&key| key.into()).collect(),
        key_url: None,
    }
}

pub async fn keys(master: &str, previous: &[&str]) -> Arc<dyn KeyWrapper> {
    key_wrapper(&secret_settings(Some(master), previous))
        .await
        .unwrap()
}

/// Keeps a data key as it is. For tests that need a key service of their own.
pub struct PlainKey;

#[async_trait]
impl KeyWrapper for PlainKey {
    fn key_id(&self) -> &'static str {
        "test"
    }
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        Ok(data_key.to_vec())
    }
    async fn unwrap(&self, _: &str, wrapped: &[u8]) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        <[u8; 32]>::try_from(wrapped)
            .map(Zeroizing::new)
            .map_err(|_| SecretError::Broken)
    }
}

pub struct Db {
    pub store: Store,
    pub pool: PgPool,
    pub tenant: TenantId,
    pub me: Access,
}

/// The settings of a `Store` with 5 connections on the database of `pool`.
pub fn settings(pool: &PgPool) -> DatabaseSettings {
    DatabaseSettings {
        url: pool.connect_options().to_url_lossy().to_string().into(),
        password: None,
        max_connections: 5,
    }
}

/// A `Store` of its own on the database of `pool`.
pub async fn store(pool: &PgPool) -> Store {
    Store::connect(&settings(pool), keys(TEST_KEY, &[]).await)
        .await
        .unwrap()
}

pub async fn tenant(pool: &PgPool) -> TenantId {
    let id = Uuid::now_v7();
    sqlx::query("insert into tenants (id, name) values ($1, 't')")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    TenantId::new(id).unwrap()
}

/// Own database, migrated, one tenant. `me` is `Access::Tenant(tenant)`.
pub async fn db() -> Db {
    db_on(database().await).await
}

/// `db()` on a database that the test made itself.
pub async fn db_on(pool: PgPool) -> Db {
    let store = store(&pool).await;
    store.migrate().await.unwrap();
    let tenant = tenant(&pool).await;
    Db {
        store,
        pool,
        tenant,
        me: Access::Tenant(tenant),
    }
}

pub fn account(address: &str) -> Account {
    Account::parse(address).unwrap()
}

/// The source of `ready`: one password for each mailbox.
pub fn imap(own: &str) -> NewConnection {
    NewConnection {
        side: Side::From,
        auth: AuthMethod::ImapBasic,
        spec: ConnectionSpec::Imap {
            host: "imap.old.example.com".into(),
            port: 993,
            tls: ImapTls::Implicit,
            account: Some(account(own)),
        },
        secret: Some(format!("pw-{own}").into()),
    }
}

/// The destination of `ready`: one secret opens every mailbox.
pub fn graph() -> NewConnection {
    NewConnection {
        side: Side::To,
        auth: AuthMethod::GraphAppOAuth,
        spec: ConnectionSpec::Graph {
            tenant_id: "tenant".into(),
            client_id: "client".into(),
            account: None,
        },
        secret: Some("app-secret".into()),
    }
}

/// The id of the secret that opens this connection, as a test of it gets it.
pub async fn credential(db: &Db, job: Uuid, connection: &NewConnection) -> Uuid {
    let method = (&connection.spec, connection.auth);
    let found = credential_for(&db.store, db.tenant, job, connection.side, method, None).await;
    found.unwrap().0
}

/// `save_test` for this connection with the secret that is stored now.
pub async fn tested(
    db: &Db,
    job: Uuid,
    connection: &NewConnection,
    result: Result<(), ErrorCode>,
) -> bool {
    let tried = (&connection.spec, credential(db, job, connection).await);
    let saved = db
        .store
        .save_test(db.me, job, connection.side, tried, result);
    saved.await.unwrap()
}

/// The scope of `ready`. The passwords of the pairs were typed for `imap` of the first source.
pub fn scope(pairs: &[(&str, &str)]) -> Scope {
    let typed_for = pairs.first().map(|(own, _)| {
        let connection = imap(own);
        (connection.spec, connection.auth)
    });
    let pairs = pairs
        .iter()
        .enumerate()
        .map(|(index, (source, dest))| Pair {
            source: account(source),
            dest: account(dest),
            source_secret: (index > 0).then(|| format!("pw-{source}").into()),
        });
    let pairs: Vec<_> = pairs.collect();
    Scope {
        is_batch: pairs.len() > 1,
        pairs,
        include: vec![],
        exclude: vec![],
        since: None,
        before: None,
        store_subjects: false,
        keep_secrets_until: Some(OffsetDateTime::now_utc() + Duration::DAY),
        typed_for,
    }
}

/// Draft, imap to graph, both sides saved and tested, scope set. The secrets are kept for one day,
/// so that a test may run the job again. The password of a source is `pw-<address>`. The first pair
/// uses the one of the connection, each further pair has its own `source_secret`.
pub async fn ready(db: &Db, pairs: &[(&str, &str)]) -> Uuid {
    ready_to(db, pairs, graph()).await
}

/// The same with IMAP at both sides.
pub async fn ready_imap(db: &Db, pairs: &[(&str, &str)]) -> Uuid {
    let side = Side::To;
    let to = NewConnection {
        side,
        ..imap(pairs[0].1)
    };
    ready_to(db, pairs, to).await
}

async fn ready_to(db: &Db, pairs: &[(&str, &str)], to: NewConnection) -> Uuid {
    let (store, me) = (&db.store, db.me);
    let job = store.create_job(db.tenant, None).await.unwrap().id;
    let providers = (ProviderId::Imap, to.spec.provider());
    let saved = store.set_providers(me, job, providers.0, providers.1).await;
    saved.unwrap();
    for connection in [imap(pairs[0].0), to] {
        let saved = store.set_connection(me, job, connection.clone()).await;
        saved.unwrap();
        assert!(tested(db, job, &connection, Ok(())).await);
    }
    store.set_scope(me, job, scope(pairs)).await.unwrap();
    job
}

/// `start_preflight`, then the end of the scan with these issues.
pub async fn awaiting(db: &Db, job: Uuid, issues: Vec<Issue>) {
    let pool = db.store.pool();
    db.store.start_preflight(db.me, job).await.unwrap();
    let scan = queue::claim(pool, "scan", LEASE, Some(job)).await.unwrap();
    let scan = scan.unwrap();
    let plan = Plan {
        issues,
        ..Plan::default()
    };
    let mut tx = pool.begin().await.unwrap();
    let current = control::finish_preflight(&mut tx, job, scan.run_no, Ok(&plan)).await;
    assert!(current.unwrap());
    queue::complete(&mut tx, &scan).await.unwrap().unwrap();
    tx.commit().await.unwrap();
}

/// Running, from a plan without issues.
pub async fn approved(db: &Db, pairs: &[(&str, &str)]) -> Uuid {
    let job = ready(db, pairs).await;
    awaiting(db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    job
}

/// Every row that an action can change, as JSON. The same text: nothing changed.
pub async fn snapshot(db: &Db) -> String {
    let mut all = Vec::new();
    for table in [
        "jobs",
        "mailboxes",
        "connections",
        "credentials",
        "folder_fixes",
        "work",
    ] {
        let rows = format!("select jsonb_agg(to_jsonb(t) order by t::text)::text from {table} t");
        let rows: Option<String> = sqlx::query_scalar(AssertSqlSafe(rows))
            .fetch_one(&db.pool)
            .await
            .unwrap();
        all.push(format!("{table}: {}\n", rows.unwrap_or_default()));
    }
    all.concat()
}

/// Keeps what a `tracing` subscriber writes.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    /// Catches every level on this thread, for as long as the guard lives.
    pub fn catch(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_writer(move || writer.clone())
                .finish(),
        )
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// ---------- both ends in memory ----------

const fn ms(n: u64) -> std::time::Duration {
    std::time::Duration::from_millis(n)
}

/// Short waits, and a lease that a busy computer keeps: a process that stands still for longer than
/// `give_up` loses its work, and the next claim begins again. So only two tests see a mailbox whose lease
/// is not renewed: `a_progress_that_is_not_saved_stops_nothing` in `relay.rs` and
/// `a_throttle_in_the_check_costs_neither_the_lease_nor_an_attempt` in `verify.rs`.
pub const FAST: Timing = Timing {
    lease: ms(60_000),
    heartbeat: ms(250),
    heartbeat_timeout: ms(150),
    give_up: ms(45_000),
    poll: ms(50),
    unit_waits: [ms(50); 4],
    message_waits: [ms(20); 3],
    throttle: ms(50),
    progress: ms(50),
    shutdown: ms(1000),
};

/// Only for a test that waits for the end of a lease, or of a query that gets no answer.
pub const SHORT_LEASE: Timing = Timing {
    lease: ms(1000),
    give_up: ms(700),
    ..FAST
};

/// `size` is what the listing reports. `raw` is what `open` gives.
#[derive(Clone)]
pub struct Msg {
    pub n: u32,
    pub message_id: Option<String>,
    pub received: OffsetDateTime,
    pub subject: String,
    pub size: Option<u64>,
    pub flags: Flags,
    pub labels: Vec<String>,
    pub kind: ItemKind,
    pub raw: Vec<u8>,
}

/// `m<n>@example.com`, received 2026-01-10T00:00:00Z plus n minutes.
pub fn msg(n: u32) -> Msg {
    let id = format!("m{n}@example.com");
    let subject = format!("Subject {n}");
    let raw = message(
        Some(&format!("<{id}>")),
        &subject,
        &format!("body {n}"),
        &[],
    );
    let start = OffsetDateTime::from_unix_timestamp(1_768_003_200).unwrap();
    Msg {
        n,
        message_id: Some(id),
        received: start + Duration::minutes(n.into()),
        subject,
        size: Some(raw.len() as u64),
        flags: Flags::default(),
        labels: vec![],
        kind: ItemKind::Mail,
        raw,
    }
}

impl Msg {
    /// One attachment more. An empty name: the part says none.
    pub fn with(mut self, name: &str, content_type: &str, bytes: &[u8]) -> Self {
        let text = String::from_utf8(self.raw).unwrap();
        let (rest, boundary) = text.trim_end().rsplit_once("\r\n--").unwrap();
        let boundary = boundary.strip_suffix("--").unwrap();
        let name = match name {
            "" => String::new(),
            name => format!("; filename=\"{name}\""),
        };
        // An attached mail must not be encoded (RFC 2046, section 5.2.1).
        let (encoding, body) = match content_type {
            "message/rfc822" => ("7bit", String::from_utf8(bytes.to_vec()).unwrap()),
            _ => ("base64", STANDARD.encode(bytes)),
        };
        let raw = format!(
            "{rest}\r\n--{boundary}\r\nContent-Type: {content_type}\r\n\
             Content-Disposition: attachment{name}\r\n\
             Content-Transfer-Encoding: {encoding}\r\n\r\n{body}\r\n--{boundary}--\r\n"
        );
        self.raw = raw.into_bytes();
        self.size = Some(self.raw.len() as u64);
        self
    }

    fn files(&self) -> Vec<AttachmentMeta> {
        mime::attachments(&RawMessage(self.raw.clone().into()))
    }
}

/// An attachment as the destination shows it, and its bytes.
type Stored = (AttachmentMeta, Vec<u8>);

/// A message where it lies. `id`, `key` and `files`: only at a destination.
#[derive(Clone)]
struct Held {
    msg: Msg,
    id: DestId,
    key: Option<MigrationKey>,
    files: Vec<Stored>,
}

/// A message at the destination, as `Fake::everything_at` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copy {
    pub n: u32,
    pub id: String,
    pub message_id: Option<String>,
    pub files: Vec<Option<String>>,
    /// The content of each of `files`.
    pub bytes: Vec<Vec<u8>>,
}

struct Place {
    path: FolderPath,
    native: String,
    selectable: bool,
    counted: bool,
    hidden: bool,
    held: Vec<Held>,
}

impl Place {
    fn folder(&self) -> Folder {
        Folder {
            path: self.path.clone(),
            native: self.native.clone(),
            role: known_role(self.path.name()),
            selectable: self.selectable,
            hidden: self.hidden,
            count: self.counted.then_some(self.held.len() as u64),
        }
    }
}

#[derive(Default)]
struct World {
    accounts: HashMap<String, Vec<Place>>,
    journal: Vec<String>,
    faults: HashMap<String, Vec<(usize, MailError)>>,
    crashes: Vec<String>,
    blocks: HashMap<String, (watch::Sender<bool>, watch::Receiver<()>)>,
    queries: Vec<ListQuery>,
    sign_ins: Vec<(String, String)>,
    written: Vec<(String, Flags, Vec<String>)>,
    ids: u32,
    puts: u32,
    added: Vec<(u32, Option<String>, Vec<u8>)>,
    hides_attachments: bool,
    stops_adding_after: Option<usize>,
    stores_attachments_as: Option<Change>,
    pace: std::time::Duration,
    after_writes: Vec<(usize, Act)>,
    keeps_ids: bool,
}

type Act = Box<dyn FnOnce(&Fake) + Send>;
type Change = Box<dyn Fn(&mut AttachmentMeta) + Send + Sync>;

impl World {
    fn place(&mut self, account: &str, folder: &[&str]) -> &mut Place {
        let path = FolderPath(folder.iter().map(|&name| name.to_owned()).collect());
        let places = self.accounts.entry(account.to_owned()).or_default();
        let at = places.iter().position(|place| place.path == path);
        let at = at.unwrap_or_else(|| {
            places.push(Place {
                native: path.to_string(),
                path,
                selectable: true,
                counted: true,
                hidden: false,
                held: vec![],
            });
            places.len() - 1
        });
        &mut places[at]
    }

    fn native(&mut self, account: &str, native: &str) -> Option<&mut Place> {
        let places = self.accounts.get_mut(account)?;
        places.iter_mut().find(|place| place.native == native)
    }

    fn fault(&mut self, call: &str) -> Result<(), MailError> {
        let mut faults = self.faults.get_mut(call).into_iter().flatten();
        match faults.find(|(times, _)| *times > 0) {
            Some((times, error)) => {
                *times -= 1;
                Err(error.clone())
            }
            None => Ok(()),
        }
    }

    fn held(&mut self, messages: Vec<Msg>) -> Vec<Held> {
        let held = |msg: Msg| {
            self.puts += 1;
            Held {
                id: DestId(format!("put-{}", self.puts)),
                key: None,
                files: self.stored(&msg),
                msg,
            }
        };
        messages.into_iter().map(held).collect()
    }

    /// What the destination makes of the attachments of this message. A damaged one has no bytes.
    fn stored(&self, msg: &Msg) -> Vec<Stored> {
        let raw = RawMessage(msg.raw.clone().into());
        let files = mime::attachments(&raw).into_iter().enumerate();
        let files = files.map(|(at, file)| {
            let bytes = mime::parts(&raw, &[at]).pop();
            self.stored_file(
                file,
                bytes.map_or_else(Vec::new, |part| part.bytes.to_vec()),
            )
        });
        files.collect()
    }

    /// The size is a little more than that of the bytes, as Microsoft 365 has it.
    fn stored_file(&self, mut file: AttachmentMeta, bytes: Vec<u8>) -> Stored {
        file.size = file.size.map(|size| size + size / 20 + 100);
        if let Some(change) = &self.stores_attachments_as {
            change(&mut file);
        }
        (file, bytes)
    }

    /// The message with this id in this folder. In another folder it is not found, because a destination
    /// without fixed ids needs the right one.
    fn message(
        &mut self,
        account: &str,
        folder: &Folder,
        id: &DestId,
    ) -> Result<&mut Held, MailError> {
        let place = self.native(account, &folder.native).into_iter();
        let mut held = place.flat_map(|place| &mut place.held);
        held.find(|held| held.id == *id).ok_or_else(|| MailError {
            class: ErrorClass::Rejected,
            code: ErrorCode::new("graph:404:ErrorItemNotFound"),
        })
    }
}

fn folder_gone() -> MailError {
    MailError {
        class: ErrorClass::Gone,
        code: ErrorCode::new("imap:folder-not-found"),
    }
}

/// A `ConnectorFactory` with both ends in memory, keyed by address. It honours `Attempt::Repeat` and
/// ignores `ListQuery.window`. A call is in the journal as soon as it begins, by a name such as
/// `source a@old.example.com`, `list_messages Inbox`, `open Inbox 7`, `ensure_folder A_B`, `write 7` or
/// `list_entries Inbox`. A repair is `attachments_of 7` and `add_attachments 7`. A fault of `list_messages Inbox 7` makes that one message `Unreadable`, one of
/// `list_messages Inbox before 7` breaks the listing there, and one of `answer to write 7` or
/// `answer to add_attachments 7` comes when all is stored already, and one of `list_entries Inbox 7`
/// leaves that message out. A block of those waits there too.
#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<World>>);

/// A call waits until this is dropped.
pub struct Block {
    reached: watch::Receiver<bool>,
    open: watch::Sender<()>,
}

impl Block {
    pub async fn reached(&self) {
        let mut reached = self.reached.clone();
        let wait = reached.wait_for(|&reached| reached);
        let came = tokio::time::timeout(ms(10_000), wait).await;
        assert!(came.is_ok(), "the call never came");
    }

    /// `false`: whoever made the call has dropped it. One receiver is that of the `Fake`.
    pub fn is_waiting(&self) -> bool {
        self.open.receiver_count() > 1
    }
}

impl Fake {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }

    /// Adds them, makes the folder.
    pub fn put(&self, account: &str, folder: &[&str], messages: Vec<Msg>) {
        let mut world = self.world();
        let held = world.held(messages);
        world.place(account, folder).held.extend(held);
    }

    /// One more folder with the same path under another native name, as no connector may list it.
    pub fn put_twin(&self, account: &str, folder: &[&str], messages: Vec<Msg>) {
        let mut world = self.world();
        let path = world.place(account, folder).path.clone();
        let held = world.held(messages);
        world.accounts.get_mut(account).unwrap().push(Place {
            native: format!("{path} twin"),
            path,
            selectable: true,
            counted: true,
            hidden: false,
            held,
        });
    }

    /// A folder that holds only other folders.
    pub fn put_container(&self, account: &str, folder: &[&str]) {
        self.world().place(account, folder).selectable = false;
    }

    /// Makes the folder. People do not see it.
    pub fn hide(&self, account: &str, folder: &[&str]) {
        self.world().place(account, folder).hidden = true;
    }

    /// The server does not say how many messages the folder holds.
    pub fn hide_count(&self, account: &str, folder: &[&str]) {
        self.world().place(account, folder).counted = false;
    }

    /// Makes the folder. It is listed with `selectable` false, and `list_messages` of it is `Rejected`, `imap:command-no`.
    pub fn cannot_select(&self, account: &str, folder: &[&str]) {
        self.put_container(account, folder);
        let refused = MailError {
            class: ErrorClass::Rejected,
            code: ErrorCode::new("imap:command-no"),
        };
        let call = format!("list_messages {}", folder.join("/"));
        self.fail(&call, usize::MAX, refused);
    }

    /// The first message n of the folder.
    pub fn remove(&self, account: &str, folder: &[&str], n: u32) {
        self.take(account, folder, n);
    }

    pub fn remove_folder(&self, account: &str, folder: &[&str]) {
        let mut world = self.world();
        let path = world.place(account, folder).path.clone();
        let places = world.accounts.get_mut(account).unwrap();
        places.retain(|place| place.path != path);
    }

    fn take(&self, account: &str, folder: &[&str], n: u32) -> Held {
        let mut world = self.world();
        let held = &mut world.place(account, folder).held;
        let at = held.iter().position(|held| held.msg.n == n).unwrap();
        held.remove(at)
    }

    /// The source is one of Microsoft 365 or Gmail: a message keeps its reference in every folder.
    pub fn keep_ids(&self) {
        self.world().keeps_ids = true;
    }

    pub fn rename_folder(&self, account: &str, from: &str, to: &str) {
        let place = &mut self.world();
        let place = place.place(account, &[from]);
        (place.path, place.native) = (FolderPath(vec![to.to_owned()]), to.to_owned());
    }

    /// Keeps id and key, makes the folder.
    pub fn move_to(&self, account: &str, folder: &[&str], n: u32, to: &[&str]) {
        let held = self.take(account, folder, n);
        self.world().place(account, to).held.push(held);
    }

    /// The user makes a second one, with the same key. It lies before the first one.
    pub fn duplicate(&self, account: &str, folder: &[&str], n: u32) {
        let first = self.take(account, folder, n);
        let mut second = first.clone();
        second.id = DestId(format!("second {}", first.id.0));
        let mut world = self.world();
        world.place(account, folder).held.extend([second, first]);
    }

    pub fn fail(&self, call: &str, times: usize, error: MailError) {
        self.world()
            .faults
            .insert(call.to_owned(), vec![(times, error)]);
    }

    /// After the faults that this call has already.
    pub fn then_fail(&self, call: &str, times: usize, error: MailError) {
        let mut world = self.world();
        let faults = world.faults.entry(call.to_owned()).or_default();
        faults.push((times, error));
    }

    /// `act` runs once, inside the `count`th successful `write`, before that call returns. After the last write of a run
    /// only the verify step is left, so a change made here is a change between the copy and the check.
    pub fn after_writes(&self, count: usize, act: impl FnOnce(&Fake) + Send + 'static) {
        self.world().after_writes.push((count, Box::new(act)));
    }

    /// The time that each item of `list_messages` takes.
    pub fn pace(&self, pace: std::time::Duration) {
        self.world().pace = pace;
    }

    /// The call panics each time.
    pub fn crash(&self, call: &str) {
        self.world().crashes.push(call.to_owned());
    }

    pub fn block(&self, call: &str) -> Block {
        let (reach, reached) = watch::channel(false);
        let (open, opened) = watch::channel(());
        let blocks = &mut self.world().blocks;
        blocks.insert(call.to_owned(), (reach, opened));
        Block { reached, open }
    }

    pub fn journal(&self) -> Vec<String> {
        self.world().journal.clone()
    }

    /// Raw list of Message-IDs, doubles stay visible.
    pub fn mail_in(&self, account: &str, folder: &[&str]) -> Vec<String> {
        let mut world = self.world();
        let held = &world.place(account, folder).held;
        held.iter()
            .map(|held| held.msg.message_id.clone().unwrap_or_default())
            .collect()
    }

    /// The attachment names of the first message n of the folder.
    pub fn files_of(&self, account: &str, folder: &[&str], n: u32) -> Vec<Option<String>> {
        let mut world = self.world();
        let held = &world.place(account, folder).held;
        let held = held.iter().find(|held| held.msg.n == n).unwrap();
        held.files.iter().map(|file| file.0.name.clone()).collect()
    }

    /// The first message n of the folder has no attachments any more.
    pub fn drop_files(&self, account: &str, folder: &[&str], n: u32) {
        self.keep_files(account, folder, n, |_| false);
    }

    /// The first message n of the folder keeps the attachments that `keeps` names by their place.
    pub fn keep_files(
        &self,
        account: &str,
        folder: &[&str],
        n: u32,
        keeps: impl Fn(usize) -> bool,
    ) {
        let mut world = self.world();
        let held = &mut world.place(account, folder).held;
        let held = held.iter_mut().find(|held| held.msg.n == n).unwrap();
        let files = std::mem::take(&mut held.files).into_iter().enumerate();
        held.files = files
            .filter(|(at, _)| keeps(*at))
            .map(|(_, file)| file)
            .collect();
    }

    /// The first message n of the folder has another name for its first attachment, if it has one.
    pub fn rename_file(&self, account: &str, folder: &[&str], n: u32, name: &str) {
        let mut world = self.world();
        let held = &mut world.place(account, folder).held;
        let held = held.iter_mut().find(|held| held.msg.n == n).unwrap();
        if let Some(file) = held.files.first_mut() {
            file.0.name = Some(name.to_owned());
        }
    }

    /// No fault is left.
    pub fn heal(&self) {
        let mut world = self.world();
        world.faults.clear();
        world.stops_adding_after = None;
        world.after_writes.clear();
    }

    /// Id and attachments of every message, by folder.
    pub fn everything_at(&self, account: &str) -> Vec<(String, Vec<Copy>)> {
        let world = self.world();
        let copy = |held: &Held| Copy {
            n: held.msg.n,
            id: held.id.0.clone(),
            message_id: held.msg.message_id.clone(),
            files: held.files.iter().map(|file| file.0.name.clone()).collect(),
            bytes: held.files.iter().map(|file| file.1.clone()).collect(),
        };
        let places = world.accounts.get(account).into_iter().flatten();
        let folder = |place: &Place| {
            let copies = place.held.iter().map(copy).collect();
            (place.path.to_string(), copies)
        };
        places.map(folder).collect()
    }

    /// Message, name and bytes of each file that `add_attachments` stored.
    pub fn added(&self) -> Vec<(u32, Option<String>, Vec<u8>)> {
        self.world().added.clone()
    }

    /// `attachments_of` answers `Unknown`.
    pub fn hide_attachments(&self) {
        self.world().hides_attachments = true;
    }

    /// The next `add_attachments` stores this many files, then the answer is lost.
    pub fn stop_adding_after(&self, files: usize) {
        self.world().stops_adding_after = Some(files);
    }

    /// What the destination makes of each attachment from now on.
    pub fn store_attachments_as(
        &self,
        change: impl Fn(&mut AttachmentMeta) + Send + Sync + 'static,
    ) {
        self.world().stores_attachments_as = Some(Box::new(change));
    }

    pub fn queries(&self) -> Vec<ListQuery> {
        self.world().queries.clone()
    }

    /// Address and password of each `source` call.
    pub fn sign_ins(&self) -> Vec<(String, String)> {
        self.world().sign_ins.clone()
    }

    /// Message-ID, flags and labels of each `write`.
    pub fn written(&self) -> Vec<(String, Flags, Vec<String>)> {
        self.world().written.clone()
    }

    fn mailbox(&self, at: &Endpoint) -> Open {
        Open {
            fake: self.clone(),
            account: at.mailbox.as_str().to_owned(),
            kept: Mutex::default(),
        }
    }

    async fn call(&self, name: String) -> Result<(), MailError> {
        self.world().journal.push(name.clone());
        self.answer(name).await
    }

    async fn answer(&self, name: String) -> Result<(), MailError> {
        let block = {
            let world = self.world();
            world.blocks.get(&name).map(|(reach, opened)| {
                reach.send_replace(true);
                opened.clone()
            })
        };
        if let Some(mut opened) = block {
            // An error: the block is dropped.
            let _ = opened.changed().await;
        }
        let mut world = self.world();
        let crashes = world.crashes.contains(&name);
        let done = world.fault(&name);
        drop(world);
        assert!(!crashes, "a crash that the test asked for");
        done
    }
}

/// One open mailbox, as source or as destination.
struct Open {
    fake: Fake,
    account: String,
    /// A destination reads its folders once, as that of Microsoft 365 does.
    kept: Mutex<Option<Vec<Folder>>>,
}

#[async_trait]
impl ConnectorFactory for Fake {
    async fn source(&self, at: &Endpoint) -> Result<Box<dyn MailSource>, MailError> {
        let open = self.mailbox(at);
        let secret = at.credential.secret.expose_secret().to_owned();
        let sign_in = (open.account.clone(), secret);
        self.world().sign_ins.push(sign_in);
        self.call(format!("source {}", open.account)).await?;
        Ok(Box::new(open))
    }

    async fn destination(&self, at: &Endpoint) -> Result<Box<dyn MailDestination>, MailError> {
        let open = self.mailbox(at);
        self.call(format!("destination {}", open.account)).await?;
        Ok(Box::new(open))
    }

    async fn probe(&self, _: Side, at: &Endpoint) -> Result<Probe, MailError> {
        let open = self.mailbox(at);
        self.call(format!("probe {}", open.account)).await?;
        Ok(Probe {
            folders: open.folders().len() as u64,
            messages: None,
        })
    }
}

impl Open {
    fn folders(&self) -> Vec<Folder> {
        let world = self.fake.world();
        let places = world.accounts.get(&self.account);
        places.into_iter().flatten().map(Place::folder).collect()
    }

    fn items(&self, folder: &Folder, attachments: bool) -> Vec<Result<ListItem, MailError>> {
        let mut world = self.fake.world();
        let Some(place) = world.native(&self.account, &folder.native) else {
            return vec![Err(folder_gone())];
        };
        let messages: Vec<_> = place.held.iter().map(|held| held.msg.clone()).collect();
        let mut items = Vec::new();
        for msg in messages {
            let at = SourceRef(msg.n.to_string());
            if let Err(error) =
                world.fault(&format!("list_messages {} before {}", folder.path, msg.n))
            {
                items.push(Err(error));
                break;
            }
            if let Err(error) = world.fault(&format!("list_messages {} {}", folder.path, msg.n)) {
                items.push(Ok(ListItem::Unreadable { at, error }));
                continue;
            }
            let attachments = if attachments {
                // The size of the encoded file, as IMAP gives it.
                let mut files = msg.files();
                for file in &mut files {
                    file.size = file.size.map(|size| size * 4 / 3);
                }
                Attachments::Known(files)
            } else {
                Attachments::Unknown
            };
            let id = msg.message_id.as_deref();
            let identity = id
                .and_then(IdentityKey::from_message_id)
                .unwrap_or_else(|| {
                    IdentityKey::from_fields(&IdentityFields {
                        from: "",
                        to: "",
                        subject: &msg.subject,
                        date: Some(msg.received),
                        body: "",
                    })
                });
            items.push(Ok(ListItem::Message(Box::new(MessageMeta {
                at,
                identity,
                message_id: msg.message_id,
                received_at: Some(msg.received),
                subject: Some(msg.subject),
                flags: msg.flags,
                labels: msg.labels,
                size: msg.size,
                attachments,
                kind: msg.kind,
            }))));
        }
        items
    }

    fn entries(&self, folder: &Folder) -> Result<Vec<Result<DestEntry, MailError>>, MailError> {
        let mut world = self.fake.world();
        let end = world.fault(&format!("end of list_entries {}", folder.path));
        let place = world.native(&self.account, &folder.native);
        let place = place.ok_or_else(folder_gone)?;
        let mut messages = place.held.clone();
        messages.retain(|held| {
            let left_out = format!("list_entries {} {}", folder.path, held.msg.n);
            world.fault(&left_out).is_ok()
        });
        let entry = |held: &Held| DestEntry {
            id: held.id.clone(),
            message_id: held.msg.message_id.clone(),
            received_at: Some(held.msg.received),
            key: held.key,
            attachments: Attachments::Unknown,
        };
        let entries = messages.iter().map(entry).map(Ok);
        Ok(entries.chain(end.err().map(Err)).collect())
    }
}

#[async_trait]
impl MailSource for Open {
    fn caps(&self) -> SourceCaps {
        SourceCaps {
            flags: true,
            received_date: true,
            date_filter: false,
            counts: true,
            attachments: false,
            cheap_listing: true,
            ids_survive_moves: self.fake.world().keeps_ids,
        }
    }

    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        self.fake.call("list_folders".to_owned()).await?;
        Ok(self.folders())
    }

    fn list_messages<'a>(
        &'a self,
        folder: &'a Folder,
        query: ListQuery,
    ) -> BoxStream<'a, Result<ListItem, MailError>> {
        stream::once(async move {
            self.fake.world().queries.push(query);
            let name = format!("list_messages {}", folder.path);
            self.fake
                .call(name)
                .await
                .map(|()| self.items(folder, query.attachments))
        })
        .flat_map(|listed| stream::iter(listed.unwrap_or_else(|error| vec![Err(error)])))
        .then(async |item| {
            let pace = self.fake.world().pace;
            if !pace.is_zero() {
                tokio::time::sleep(pace).await;
            }
            item
        })
        .boxed()
    }

    async fn open(&self, folder: &Folder, at: &SourceRef) -> Result<Opened, MailError> {
        let name = format!("open {} {}", folder.path, at.0);
        self.fake.call(name).await?;
        let world = self.fake.world();
        let keeps_ids = world.keeps_ids;
        let places = world.accounts.get(&self.account).into_iter().flatten();
        let places = places.filter(|place| keeps_ids || place.native == folder.native);
        let mut held = places.flat_map(|place| &place.held);
        let found = held.find(|held| held.msg.n.to_string() == at.0);
        let msg = &found
            .ok_or_else(|| MailError {
                class: ErrorClass::Gone,
                code: ErrorCode::new("imap:message-gone"),
            })?
            .msg;
        Ok(Opened {
            raw: RawMessage(msg.raw.clone().into()),
            flags: msg.flags,
            labels: msg.labels.clone(),
        })
    }
}

#[async_trait]
impl MailDestination for Open {
    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        self.fake
            .call("list_folders at the destination".to_owned())
            .await?;
        let mut kept = self.kept.lock().unwrap();
        Ok(kept.get_or_insert_with(|| self.folders()).clone())
    }

    async fn ensure_folder(&self, path: &FolderPath) -> Result<Folder, MailError> {
        self.fake.call(format!("ensure_folder {path}")).await?;
        let mut kept = self.kept.lock().unwrap();
        let kept = kept.get_or_insert_with(|| self.folders());
        let mut world = self.fake.world();
        // As at Microsoft 365, letter case makes no other folder.
        let known = world.accounts.get(&self.account).into_iter().flatten();
        let known: Vec<_> = known.map(|place| place.path.clone()).collect();
        let name = |path: &FolderPath| lower(&path.to_string());
        let same = known.iter().find(|at| name(at) == name(path));
        let path = if known.contains(path) {
            path
        } else {
            same.unwrap_or(path)
        };
        let names: Vec<_> = path.segments().iter().map(String::as_str).collect();
        let folder = world.place(&self.account, &names).folder();
        drop(world);
        if kept.iter().all(|known| known.native != folder.native) {
            kept.push(folder.clone());
        }
        Ok(folder)
    }

    async fn write(
        &self,
        to: &Folder,
        request: WriteRequest<'_>,
        journal: &dyn WriteJournal,
    ) -> Result<Written, MailError> {
        let meta = request.meta;
        self.fake.call(format!("write {}", meta.at.0)).await?;
        let key = Some(request.key);
        let id = {
            let mut world = self.fake.world();
            if let Attempt::Repeat { draft } = &request.attempt {
                let place = world.native(&self.account, &to.native).unwrap();
                if let Some(there) = place.held.iter().find(|held| held.key == key) {
                    return Ok(Written::AlreadyThere(there.id.clone()));
                }
                // As the connector does with half a message: it lies in Drafts and has no key.
                if let Some(drafts) = world.native(&self.account, "Drafts") {
                    let is_half =
                        |held: &Held| held.key.is_none() && Some(&held.id) == draft.as_ref();
                    drafts.held.retain(|held| !is_half(held));
                }
            }
            world.ids += 1;
            DestId(format!("id-{}", world.ids))
        };
        journal.draft_created(&id).await?;
        let message_id = meta.message_id.clone();
        let own = msg(meta.at.0.parse().unwrap());
        let msg = Msg {
            message_id: message_id.clone(),
            received: meta.received_at.unwrap_or(own.received),
            flags: meta.flags,
            labels: meta.labels.clone(),
            raw: request.raw.0.to_vec(),
            ..own
        };
        let line = (
            message_id.unwrap_or_default(),
            meta.flags,
            meta.labels.clone(),
        );
        let count = {
            let mut world = self.fake.world();
            let files = world.stored(&msg);
            let place = world.native(&self.account, &to.native).unwrap();
            place.held.push(Held {
                msg,
                id: id.clone(),
                key,
                files,
            });
            world.written.push(line);
            world.written.len()
        };
        self.fake
            .answer(format!("answer to write {}", meta.at.0))
            .await?;
        let due: Vec<_> = {
            let mut world = self.fake.world();
            let due = world.after_writes.extract_if(.., |(at, _)| *at == count);
            due.collect()
        };
        for (_, act) in due {
            act(&self.fake);
        }
        Ok(Written::Created(id))
    }

    fn list_entries<'a>(
        &'a self,
        folder: &'a Folder,
    ) -> BoxStream<'a, Result<DestEntry, MailError>> {
        stream::once(async move {
            let name = format!("list_entries {}", folder.path);
            self.fake.call(name).await?;
            self.entries(folder)
        })
        .flat_map(|listed| {
            let entries = match listed {
                Ok(entries) => entries,
                Err(error) => vec![Err(error)],
            };
            stream::iter(entries)
        })
        .boxed()
    }

    async fn add_attachments(
        &self,
        folder: &Folder,
        at: &DestId,
        parts: Vec<Part>,
    ) -> Result<(), MailError> {
        let n = self.fake.world().message(&self.account, folder, at)?.msg.n;
        self.fake.call(format!("add_attachments {n}")).await?;
        let stops = {
            let mut world = self.fake.world();
            let stops = world.stops_adding_after.take();
            for part in parts.into_iter().take(stops.unwrap_or(usize::MAX)) {
                let name = Some(part.name).filter(|name| !name.is_empty());
                world.added.push((n, name.clone(), part.bytes.to_vec()));
                let file = AttachmentMeta {
                    name,
                    size: Some(part.bytes.len() as u64),
                    content_type: Some(part.content_type),
                };
                let file = world.stored_file(file, part.bytes.to_vec());
                world.message(&self.account, folder, at)?.files.push(file);
            }
            stops
        };
        if stops.is_some() {
            return Err(MailError {
                class: ErrorClass::Transient { retry_after: None },
                code: ErrorCode::new("graph:connection-lost"),
            });
        }
        self.fake
            .answer(format!("answer to add_attachments {n}"))
            .await
    }

    async fn attachments_of(&self, folder: &Folder, at: &DestId) -> Result<Attachments, MailError> {
        let n = self.fake.world().message(&self.account, folder, at)?.msg.n;
        self.fake.call(format!("attachments_of {n}")).await?;
        let mut world = self.fake.world();
        if world.hides_attachments {
            return Ok(Attachments::Unknown);
        }
        let files = &world.message(&self.account, folder, at)?.files;
        Ok(Attachments::Known(
            files.iter().map(|file| file.0.clone()).collect(),
        ))
    }
}

/// Default settings.
pub fn engine(db: &Db, fake: &Arc<Fake>) -> Arc<Engine> {
    engine_with(db, fake, EngineSettings::default())
}

pub fn engine_with(db: &Db, fake: &Arc<Fake>, settings: EngineSettings) -> Arc<Engine> {
    engine_on(&db.store, fake, settings, FAST)
}

pub fn engine_on(
    store: &Store,
    fake: &Arc<Fake>,
    settings: EngineSettings,
    timing: Timing,
) -> Arc<Engine> {
    Engine::with_timing(
        store.clone(),
        fake.clone(),
        None,
        settings,
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        timing,
    )
}

/// Waits for a finished status. Fails after 20 s.
pub async fn finished(db: &Db, job: Uuid) -> JobStatus {
    finished_within(db, job, ms(20_000)).await
}

pub async fn finished_within(db: &Db, job: Uuid, limit: std::time::Duration) -> JobStatus {
    use JobStatus as S;
    let wait = async {
        loop {
            let status = db.store.job(db.me, job).await.unwrap().status;
            if matches!(status, S::Completed | S::Partial | S::Failed | S::Cancelled) {
                return status;
            }
            tokio::time::sleep(ms(10)).await;
        }
    };
    let status = tokio::time::timeout(limit, wait).await;
    assert!(status.is_ok(), "the job never ended");
    status.unwrap()
}

/// `Engine::run`, stops at a finished status, fails after 20 s.
pub async fn run_to_end(db: &Db, fake: &Arc<Fake>, job: Uuid) -> JobStatus {
    run_to_end_with(db, fake, job, EngineSettings::default()).await
}

pub async fn run_to_end_with(
    db: &Db,
    fake: &Arc<Fake>,
    job: Uuid,
    settings: EngineSettings,
) -> JobStatus {
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine_with(db, fake, settings).run(stop.clone()));
    let status = finished(db, job).await;
    stop.cancel();
    run.await.unwrap().unwrap();
    status
}
