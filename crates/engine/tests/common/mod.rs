#![allow(dead_code, clippy::unwrap_used)]
//! What the database tests of this crate share.

use std::{
    io,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use emaigrator_core::{Access, DatabaseSettings, SecretMode, SecretSettings, TenantId};
use emaigrator_engine::{KeyWrapper, SecretError, Store, key_wrapper};
use emaigrator_testkit::database;
use sqlx::{ConnectOptions, PgPool};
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
