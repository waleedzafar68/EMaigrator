//! A database for one test.

use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::{
    AssertSqlSafe, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use uuid::Uuid;

/// An empty database `em_t_*` on the server named by `TEST_DATABASE_URL`. The database that the URL
/// names is only used to create it. A pool cannot drop its own database, so each call drops those
/// that are older than 1 hour.
///
/// # Panics
/// When the server cannot be reached or refuses the database.
#[expect(clippy::expect_used, reason = "a test helper")]
pub async fn database() -> PgPool {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL: a PostgreSQL server");
    let server: PgConnectOptions = url.parse().expect("TEST_DATABASE_URL: not a URL");
    let admin = pool(server.clone()).await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs();

    let old: Vec<String> =
        sqlx::query_scalar(r"select datname::text from pg_database where datname like 'em\_t\_%'")
            .fetch_all(&admin)
            .await
            .expect("the list of databases");
    for name in old {
        let made = name.split('_').nth(2).and_then(|s| s.parse::<u64>().ok());
        if made.is_some_and(|made| made + 3600 < now) {
            // Another test may drop it at the same moment, or still use it.
            let drop = format!(r#"drop database if exists "{name}""#);
            let _ = sqlx::query(AssertSqlSafe(drop)).execute(&admin).await;
        }
    }

    let name = format!("em_t_{now}_{}", Uuid::now_v7().simple());
    // `template0`: the default template fails when anybody is connected to it.
    let create = format!("create database {name} template template0");
    sqlx::query(AssertSqlSafe(create))
        .execute(&admin)
        .await
        .expect("a new database");
    admin.close().await;
    pool(server.database(&name)).await
}

/// Two connections: every test process shares the 100 that PostgreSQL allows.
#[expect(clippy::expect_used, reason = "a test helper")]
async fn pool(options: PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("a connection to TEST_DATABASE_URL")
}
