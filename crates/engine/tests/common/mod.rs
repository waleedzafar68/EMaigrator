#![allow(dead_code, clippy::unwrap_used)]
//! What the database tests of this crate share.

use std::{
    io,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use emaigrator_connectors::{ConnectionSpec, ImapTls};
use emaigrator_core::{
    Access, Account, AuthMethod, DatabaseSettings, ErrorCode, Issue, Plan, ProviderId, SecretMode,
    SecretSettings, Side, TenantId,
};
use emaigrator_engine::{
    KeyWrapper, LEASE, NewConnection, Pair, Scope, SecretError, Store, control, key_wrapper, queue,
    secrets::credential_for,
};
use emaigrator_testkit::database;
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use time::{Duration, OffsetDateTime};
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

/// The settings of a `Store` with 4 connections on the database of `pool`.
pub fn settings(pool: &PgPool) -> DatabaseSettings {
    DatabaseSettings {
        url: pool.connect_options().to_url_lossy().to_string().into(),
        password: None,
        max_connections: 4,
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
    let (store, me) = (&db.store, db.me);
    let job = store.create_job(db.tenant, None).await.unwrap().id;
    let (from, to) = (ProviderId::Imap, ProviderId::Graph);
    store.set_providers(me, job, from, to).await.unwrap();
    for connection in [imap(pairs[0].0), graph()] {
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
    db.store.approve(db.me, job, vec![]).await.unwrap();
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
