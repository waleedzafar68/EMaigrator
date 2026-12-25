//! `emaigrator report`

use std::{
    fs::File,
    io::{ErrorKind, Write},
    path::PathBuf,
};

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
        None => {
            context.console.written = true;
            &mut *context.console.out
        }
        Some(path) => {
            opened = File::create(path).map_err(|error| {
                Failure::config(format!("Could not write {}: {error}", full(path)))
            })?;
            &mut opened
        }
    };
    let written = async {
        match csv::ledger(&app.store, access, id, out).await {
            Ok(()) => Ok(()),
            // As with `| head`: the reader has seen enough.
            Err(ReportError::Write(error)) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
            Err(ReportError::Store(error)) => Err(error.into()),
            Err(ReportError::Write(error)) => Err(Failure::config(format!(
                "Could not write the report: {error}"
            ))),
        }
    };
    unless(&context.stop, written).await?;
    Ok(Exit::Success)
}
