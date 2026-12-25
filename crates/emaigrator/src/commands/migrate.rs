//! `emaigrator migrate`

use emaigrator_engine::{Store, StoreError};

use super::{Context, unless};
use crate::cli::{Exit, Failure};

pub async fn command(context: Context<'_, '_>) -> Result<Exit, Failure> {
    let (settings, _telemetry) = context.settings()?;
    let app = context.build(settings).await?;
    unless(&context.stop, migrate(&app.store)).await?;
    context.console.note("The database is up to date.");
    Ok(Exit::Success)
}

pub(super) async fn migrate(store: &Store) -> Result<(), Failure> {
    store.migrate().await.map_err(refused)
}

/// Why `Store::migrate` did not work.
pub(super) fn refused(error: StoreError) -> Failure {
    match error {
        StoreError::NotReady("SCHEMA_OUT_OF_DATE") => Failure::new(
            Exit::Connection,
            "This database was changed by a newer version of the program. Use that version.",
        ),
        error => error.into(),
    }
}
