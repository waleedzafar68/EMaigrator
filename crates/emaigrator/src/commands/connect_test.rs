//! `emaigrator connect test`

use emaigrator_connectors::{ConnectorFactory, Credential, Endpoint};
use emaigrator_core::Side;

use super::{Context, unless};
use crate::{
    build::connectors,
    cli::{Exit, Failure},
    output::{Connected, explained},
    profile::Profile,
    prompt::{secret, source_secrets},
};

/// Opens no database.
pub async fn command(context: Context<'_, '_>, side: Side) -> Result<Exit, Failure> {
    let profile = Profile::read(context.options.profile.as_deref())?;
    let connection = profile.connection(side)?;
    let sources = match side {
        Side::From => profile.sources(&connection)?,
        Side::To => Vec::new(),
    };
    let (settings, _telemetry) = context.settings()?;
    let connectors = connectors(&settings, context.urls.clone())?;
    let (console, stop) = (context.console, &context.stop);
    let (spec, auth) = (connection.spec, connection.auth);
    let secret = match side {
        Side::From => {
            let (how, of) = ((spec.provider(), auth), [connection.account.clone()]);
            source_secrets(console, stop, how, &sources, &of)
                .await?
                .remove(0)
        }
        Side::To => secret(console, stop, side, spec.provider(), auth).await?,
    };
    let at = Endpoint {
        spec,
        credential: Credential { auth, secret },
        mailbox: connection.account,
    };
    let tested = unless(stop, async { Ok(connectors.probe(side, &at).await) }).await?;
    let tested = tested.map_err(|error| error.code);
    console.result(&Connected::from(&tested))?;
    Ok(match tested {
        Ok(_) => Exit::Success,
        Err(code) => {
            console.note(&explained(&code));
            Exit::Connection
        }
    })
}
