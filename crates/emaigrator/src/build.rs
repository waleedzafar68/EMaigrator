//! The only place that puts the parts of the program together (G-10, G-96, G-100).

use std::sync::Arc;

use emaigrator_connectors::{BaseUrls, Connectors};
use emaigrator_core::Settings;
use emaigrator_engine::{Engine, Store, StoreError, key_wrapper};
use emaigrator_server::AppState;

#[derive(thiserror::Error, Debug)]
pub enum BuildError {
    /// Names the setting, never its value.
    #[error("{0}")]
    Settings(String),
    #[error("database: {0}")]
    Database(String),
    #[error("secrets: {0}")]
    Secrets(String),
}

/// `main`, the command line and every end-to-end test call it. `urls` is the only thing a test may change.
pub async fn build(settings: Settings, urls: BaseUrls) -> Result<AppState, BuildError> {
    let keys = key_wrapper(&settings.secrets)
        .await
        .map_err(|error| BuildError::Secrets(error.to_string()))?;
    let store = Store::connect(&settings.database, keys)
        .await
        .map_err(|error| match error {
            // The text of `sqlx` repeats the value.
            StoreError::Database(sqlx::Error::Configuration(_)) => BuildError::Settings(
                "database.url: has a value that is not allowed, such as a wrong sslmode or port"
                    .to_owned(),
            ),
            StoreError::Database(error) => BuildError::Database(database(&error)),
            other => BuildError::Database(other.to_string()),
        })?;
    let connectors = connectors(&settings, urls)?;
    let mailer = None;
    let engine = Engine::new(
        store.clone(),
        connectors,
        mailer.clone(),
        settings.engine,
        settings.retention,
        settings.public_url.clone(),
    );
    Ok(AppState {
        store,
        engine,
        mailer,
        settings: Arc::new(settings),
    })
}

/// Only the way to the mail servers: `connect test` needs no database.
pub fn connectors(settings: &Settings, urls: BaseUrls) -> Result<Arc<Connectors>, BuildError> {
    let (imap, graph) = (settings.imap.clone(), settings.graph);
    Connectors::new(imap, graph, settings.limits, urls)
        .map_err(|error| BuildError::Settings(error.to_string()))
}

/// What a person can do something about. A server that answered was reached.
pub(crate) fn database(error: &sqlx::Error) -> String {
    tracing::debug!("the database: {error}");
    match error {
        sqlx::Error::Database(answer) => {
            format!("The database refused: {}.", answer.message())
        }
        _ => "The database cannot be reached.".to_owned(),
    }
}
