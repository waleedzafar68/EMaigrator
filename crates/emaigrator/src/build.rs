//! The only place that puts the parts of the program together (G-10, G-96, G-100).

use std::sync::Arc;

use emaigrator_connectors::{BaseUrls, Connectors};
use emaigrator_core::Settings;
use emaigrator_engine::{
    Engine, KeyWrapper, NoKey, SecretError, Store, StoreError, key_wrapper, smtp_mailer,
};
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
    let mailer = settings.smtp.as_ref().map(smtp_mailer).transpose();
    let mailer = mailer.map_err(|error| BuildError::Settings(error.to_string()))?;
    let keys = key_wrapper(&settings.secrets)
        .await
        .map_err(|error| match error {
            SecretError::Config(text) => BuildError::Settings(text),
            other => BuildError::Secrets(other.to_string()),
        })?;
    let store = connect(&settings, keys).await?;
    let connectors = connectors(&settings, urls)?;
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

/// Only the database, for the commands that read: they need no key, and work while a key service is away.
pub async fn reader(settings: &Settings) -> Result<Store, BuildError> {
    connect(settings, Arc::new(NoKey)).await
}

async fn connect(settings: &Settings, keys: Arc<dyn KeyWrapper>) -> Result<Store, BuildError> {
    let store = Store::connect(&settings.database, keys).await;
    store.map_err(|error| match error {
        // The text of `sqlx` repeats the value.
        StoreError::Database(sqlx::Error::Configuration(_)) => BuildError::Settings(
            "database.url: has a value that is not allowed, such as a wrong sslmode or port"
                .to_owned(),
        ),
        StoreError::Database(error) => BuildError::Database(database(&error)),
        other => BuildError::Database(other.to_string()),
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
            let mut text = format!("The database refused: {}.", answer.message());
            // A wrong password. With Docker only the first start sets it, so a new one in deploy/.env does not help.
            if answer.code().as_deref() == Some("28P01") {
                text.push_str(" Check database.password, or the password in database.url. With Docker: POSTGRES_PASSWORD in deploy/.env must be the one of the first start.");
            }
            text
        }
        sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut => {
            "The database cannot be reached.".to_owned()
        }
        sqlx::Error::Tls(_) => {
            "A secure connection to the database could not be set up. Check sslmode and sslrootcert in database.url."
                .to_owned()
        }
        _ => "The database gave an answer that this program cannot use.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use sqlx::error::{DatabaseError, ErrorKind};

    use super::database;

    #[test]
    fn only_a_database_that_was_not_reached_is_called_away() {
        let away = "The database cannot be reached.";
        assert_eq!(database(&sqlx::Error::PoolTimedOut), away);
        assert_ne!(database(&sqlx::Error::RowNotFound), away);
    }

    #[test]
    fn a_wrong_password_names_the_one_of_the_first_start() {
        let text = database(&refusal("28P01"));
        assert_eq!(
            text,
            "The database refused: no. Check database.password, or the password in database.url. With Docker: POSTGRES_PASSWORD in deploy/.env must be the one of the first start."
        );
        assert_eq!(database(&refusal("42501")), "The database refused: no.");
    }

    /// What a server answers, with this code.
    fn refusal(code: &'static str) -> sqlx::Error {
        sqlx::Error::Database(Box::new(Refusal(code)))
    }

    #[derive(Debug)]
    struct Refusal(&'static str);

    impl std::fmt::Display for Refusal {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("no")
        }
    }

    impl std::error::Error for Refusal {}

    impl DatabaseError for Refusal {
        fn message(&self) -> &'static str {
            "no"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(self.0.into())
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }
}
