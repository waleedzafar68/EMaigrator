#![allow(dead_code, clippy::unwrap_used)]
//! What the database tests of this crate share.

use std::sync::Arc;

use async_trait::async_trait;
use emaigrator_core::{Access, DatabaseSettings, TenantId};
use emaigrator_engine::{KeyWrapper, SecretError, Store};
use emaigrator_testkit::database;
use sqlx::{ConnectOptions, PgPool};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Keeps a data key as it is. 03.3 brings the real one.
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
    Store::connect(&settings(pool), Arc::new(PlainKey))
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
    let pool = database().await;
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
