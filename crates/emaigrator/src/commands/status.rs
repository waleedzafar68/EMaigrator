//! `emaigrator status`

use uuid::Uuid;

use super::{Context, numbers, unless};
use crate::{
    cli::{Exit, Failure},
    output::State,
};

pub async fn command(context: Context<'_, '_>, id: Uuid) -> Result<Exit, Failure> {
    let (settings, _telemetry) = context.settings()?;
    let (app, access) = context.current(settings).await?;
    let state = unless(&context.stop, numbers(&app.store, access, id)).await?;
    context.console.result(&State::from(state))?;
    Ok(Exit::Success)
}
