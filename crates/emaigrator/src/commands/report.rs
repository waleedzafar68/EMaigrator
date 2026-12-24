//! `emaigrator report`

use std::{fs::File, io::Write, path::PathBuf};

use emaigrator_server::report::csv::{self, ReportError};
use uuid::Uuid;

use super::{Context, find, unless};
use crate::{
    cli::{Exit, Failure},
    profile::full,
};

pub async fn command(
    context: Context<'_, '_>,
    id: Uuid,
    file: Option<PathBuf>,
) -> Result<Exit, Failure> {
    let (settings, _telemetry) = context.settings()?;
    let (app, access) = context.current(settings).await?;
    // Before the file: an unknown id must not empty the report of another migration.
    unless(&context.stop, find(&app.store, access, id)).await?;
    let mut opened;
    let out: &mut (dyn Write + Send) = match &file {
        None => &mut *context.console.out,
        Some(path) => {
            opened = File::create(path).map_err(|error| {
                Failure::config(format!("Could not write {}: {error}", full(path)))
            })?;
            &mut opened
        }
    };
    let written = async {
        let written = csv::ledger(&app.store, access, id, out).await;
        written.map_err(|error| match error {
            ReportError::Store(error) => error.into(),
            ReportError::Write(error) => {
                Failure::config(format!("Could not write the report: {error}"))
            }
        })
    };
    unless(&context.stop, written).await?;
    Ok(Exit::Success)
}
