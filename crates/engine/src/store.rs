//! The pool, the schema, and what every read of rows shares.

use std::{
    io::ErrorKind,
    str::FromStr,
    sync::{Arc, Once},
};

use emaigrator_core::{DatabaseSettings, JobStatus};
use secrecy::ExposeSecret;
use serde::{Deserialize, Deserializer};
use sqlx::{
    ConnectOptions, Connection, PgPool,
    migrate::MigrateError,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use tokio::time::timeout;
use tracing::subscriber::{NoSubscriber, with_default};

use crate::{HEARTBEAT_TIMEOUT, KeyWrapper, SecretError, events::Reader};

#[derive(thiserror::Error, Debug)]
pub enum StoreError {
    /// Also the answer for another tenant's id.
    #[error("not found")]
    NotFound,
    #[error("not allowed while the job is {0:?}")]
    InvalidState(JobStatus),
    /// A stable code from CONTRACTS section 9, for example `CONNECTION_NOT_TESTED`. `VALIDATION_FAILED`: a new secret is needed, or
    /// input the caller should have checked. Two are for the start only: `DOTNET_DATABASE`, `SCHEMA_OUT_OF_DATE`.
    #[error("{0}")]
    NotReady(&'static str),
    #[error("database")]
    Database(#[from] sqlx::Error),
    #[error("secret store")]
    Secret(#[from] SecretError),
}

/// Keyset paging: `after` is the last id of the page before. `limit` 1 to 500, default 100.
#[derive(Clone, Debug, Default)]
pub struct Page {
    pub after: Option<String>,
    pub limit: Option<u16>,
}

/// Begins a transaction whose reads are all of one moment.
pub(crate) const SNAPSHOT: &str = "begin isolation level repeatable read, read only";

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
    pub(crate) keys: Arc<dyn KeyWrapper>,
    /// Shared by the event streams of this process.
    pub(crate) reader: Arc<Reader>,
}

impl Store {
    pub async fn connect(
        db: &DatabaseSettings,
        keys: Arc<dyn KeyWrapper>,
    ) -> Result<Self, StoreError> {
        // The parser logs unknown parameters and broken lines of a password file with their text.
        let mut options = with_default(NoSubscriber::default(), || {
            PgConnectOptions::from_str(db.url.expose_secret())
        })?;
        if let Some(password) = &db.password {
            options = options.password(password.expose_secret());
        }
        let options = options
            // `sqlx` logs a slow statement with its full text (G-50).
            .disable_statement_logging()
            // A frozen or cut off worker must not keep its row locks for hours (CONTRACTS section 5).
            .options([
                ("idle_in_transaction_session_timeout", "30s"),
                ("tcp_keepalives_idle", "30"),
                ("tcp_keepalives_interval", "10"),
                ("tcp_keepalives_count", "3"),
            ]);
        let pool = PgPoolOptions::new()
            .max_connections(db.max_connections)
            // A statement that waits for a lock would else wait on after its program has left it, and keep the
            // locks of its transaction. Not in the options above: a server on Windows refuses the value, and
            // there it would refuse the connection.
            .after_connect(|connection, _| {
                Box::pin(async move {
                    static WARN: Once = Once::new();
                    let set = sqlx::raw_sql("set client_connection_check_interval = '5s'");
                    match set.execute(connection).await {
                        // invalid_parameter_value
                        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("22023") => {
                            WARN.call_once(|| {
                                tracing::warn!(
                                    "the database server does not take client_connection_check_interval: \
                                     a request that was given up can hold its locks for longer"
                                );
                            });
                            Ok(())
                        }
                        set => set.map(drop),
                    }
                })
            })
            // `sqlx` asks a connection whether it is alive before it goes back, without a limit: one that went
            // silent within a query would keep its place in the pool. An error here closes it. Not covered:
            // `sqlx` asks again after this, still without a limit, so one that goes silent just then keeps its
            // place. The engine ends when no round has worked for ten leases.
            .after_release(|connection, _| {
                Box::pin(async move {
                    let late = |_| Err(sqlx::Error::Io(ErrorKind::TimedOut.into()));
                    let alive = timeout(HEARTBEAT_TIMEOUT, connection.ping()).await;
                    alive.unwrap_or_else(late).map(|()| true)
                })
            })
            .connect_with(options)
            .await?;
        let reader = Arc::default();
        Ok(Self { pool, keys, reader })
    }

    #[doc(hidden)]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Holds a PostgreSQL advisory lock, so two starting processes cannot both migrate.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        let dotnet: bool =
            sqlx::query_scalar(r#"select to_regclass('"__EFMigrationsHistory"') is not null"#)
                .fetch_one(&self.pool)
                .await?;
        if dotnet {
            return Err(StoreError::NotReady("DOTNET_DATABASE"));
        }
        // `run` takes the lock itself, and gives it back only on success: the connection ends with it.
        let mut connection = self.pool.acquire().await?;
        connection.close_on_drop();
        sqlx::migrate!()
            .run(&mut *connection)
            .await
            .map_err(|error| match error {
                MigrateError::VersionMissing(_) => StoreError::NotReady("SCHEMA_OUT_OF_DATE"),
                other => StoreError::Database(other.into()),
            })
    }

    /// Database answers, schema is current, a wrap and unwrap works. A key service on the network is
    /// not asked: `key_wrapper` proved it, and while it is away the work waits.
    pub async fn ready(&self) -> Result<(), StoreError> {
        // No row when any migration failed, or none ran.
        let applied: Result<Option<Option<i64>>, _> = sqlx::query_scalar(
            "select max(version) from _sqlx_migrations having bool_and(success)",
        )
        .fetch_optional(&self.pool)
        .await;
        let applied = match applied {
            // No such table: nothing was ever migrated.
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => None,
            other => other?.flatten(),
        };
        if applied != sqlx::migrate!().iter().map(|m| m.version).max() {
            return Err(StoreError::NotReady("SCHEMA_OUT_OF_DATE"));
        }

        if self.keys.is_remote() {
            return Ok(());
        }
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|_| SecretError::Unavailable)?;
        let wrapped = self.keys.wrap(&key).await?;
        if *self.keys.unwrap(self.keys.key_id(), &wrapped).await? != key {
            return Err(SecretError::Broken.into());
        }
        Ok(())
    }
}

/// A text or JSON value of a row. One that the type does not know is an error, never a default.
pub(crate) fn decode<'de, T, D>(value: D) -> Result<T, sqlx::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
    D::Error: std::error::Error + Send + Sync + 'static,
{
    T::deserialize(value).map_err(|error| sqlx::Error::Decode(Box::new(error)))
}
