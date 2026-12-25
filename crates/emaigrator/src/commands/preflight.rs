//! `emaigrator preflight`, and the job that a profile makes until its scan has ended.

use std::time::Duration;

use emaigrator_core::{Access, ErrorCode, JobStatus, Mode, Plan, ProviderId, Severity, Side};
use emaigrator_engine::{NewConnection, Scope, StoreError, control};
use emaigrator_server::AppState;
use secrecy::SecretString;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Context, find, unless};
use crate::{
    cli::{Exit, Failure},
    output::{Checked, Console, explained},
    profile::{Connection, Profile},
    prompt::secret,
};

/// For the last words to the database after an error or Ctrl+C. A silent connection must not hold the program.
const DELETE: Duration = Duration::from_secs(10);

pub async fn command(context: Context<'_, '_>) -> Result<Exit, Failure> {
    let wanted = Wanted::read(context.options.profile.as_deref())?;
    let (settings, _telemetry) = context.settings()?;
    let secrets = wanted.secrets(context.console, &context.stop).await?;
    let (app, access) = context.migrated(settings).await?;
    let job = create(&app, access).await?;
    let plan = scan(&app, access, job, wanted, secrets, &context.stop).await;
    let printed = plan.and_then(|plan| {
        context.console.result(&Checked::from(&plan))?;
        let blocked = plan
            .issues
            .iter()
            .any(|issue| issue.severity == Severity::Blocker);
        Ok(if blocked {
            Exit::PreflightBlocked
        } else {
            Exit::Success
        })
    });
    let deleted = delete(&app, access, job).await;
    match (printed, deleted) {
        (Err(failure), Err(also)) => {
            context.console.note(&also.text);
            Err(failure)
        }
        (printed, deleted) => deleted.and(printed),
    }
}

/// A whole profile, checked.
pub(super) struct Wanted {
    from: Connection,
    to: Connection,
    scope: Scope,
}

impl Wanted {
    pub fn read(profile: Option<&std::path::Path>) -> Result<Self, Failure> {
        let profile = Profile::read(profile)?;
        let from = profile.connection(Side::From)?;
        let to = profile.connection(Side::To)?;
        let scope = profile.scope(&from, &to)?;
        Ok(Self { from, to, scope })
    }

    pub async fn secrets(
        &self,
        console: &mut Console<'_>,
        stop: &CancellationToken,
    ) -> Result<[SecretString; 2], Failure> {
        let mut ask = async |of: &Connection| {
            secret(console, stop, of.side, of.spec.provider(), of.auth).await
        };
        Ok([ask(&self.from).await?, ask(&self.to).await?])
    }
}

/// Not dropped at Ctrl+C: nobody would delete a job whose id is lost.
pub(super) async fn create(app: &AppState, access: Access) -> Result<Uuid, Failure> {
    let Access::Tenant(tenant) = access else {
        return Err(Failure::config("The command line works in one tenant."));
    };
    Ok(app.store.create_job(tenant, None).await?.id)
}

/// Saves and tests both sides, then scans. The caller deletes the job when this fails.
pub(super) async fn scan(
    app: &AppState,
    access: Access,
    job: Uuid,
    wanted: Wanted,
    secrets: [SecretString; 2],
    stop: &CancellationToken,
) -> Result<Plan, Failure> {
    let store = &app.store;
    let Wanted { from, to, scope } = wanted;
    let prepared = async {
        let providers: [ProviderId; 2] = [from.spec.provider(), to.spec.provider()];
        store
            .set_providers(access, job, providers[0], providers[1])
            .await?;
        for (
            Connection {
                side, auth, spec, ..
            },
            secret,
        ) in [from, to].into_iter().zip(secrets)
        {
            let connection = NewConnection {
                side,
                auth,
                spec,
                secret: Some(secret),
            };
            store.set_connection(access, job, connection).await?;
        }
        store.set_scope(access, job, scope).await?;
        for side in [Side::From, Side::To] {
            if let Err(code) = app.engine.test_connection(access, job, side).await? {
                let name = if side == Side::From { "from" } else { "to" };
                let text = format!(
                    "The connection of '{name}' does not work. {}",
                    explained(&code)
                );
                return Err(Failure::new(Exit::Connection, text));
            }
        }
        store.start_preflight(access, job).await?;
        Ok(())
    };
    unless(stop, prepared).await?;
    let status = run_job(app, job, stop).await?;
    let found = find(store, access, job).await?;
    match (status, found.plan) {
        (JobStatus::AwaitingApproval, Some(plan)) => Ok(plan),
        (JobStatus::PreFlight, _) => Err(Failure::cancelled()),
        (JobStatus::Draft, _) => {
            let reason = found
                .error_code
                .as_ref()
                .map_or_else(String::new, explained);
            let text = format!("The pre-flight could not end. {reason}");
            Err(Failure::new(Exit::Connection, text))
        }
        (status, _) => {
            let text = format!("Somebody else changed the migration, it is {status:?} now.");
            Err(Failure::new(Exit::Failed, text))
        }
    }
}

/// `Engine::run_job`, also when a server on the same database has done the work already.
pub(super) async fn run_job(
    app: &AppState,
    job: Uuid,
    stop: &CancellationToken,
) -> Result<JobStatus, Failure> {
    match app.engine.clone().run_job(job, stop.clone()).await {
        Err(StoreError::InvalidState(status)) => Ok(status),
        Err(_) if stop.is_cancelled() => Err(Failure::cancelled()),
        ended => Ok(ended?),
    }
}

/// Before the approval a job has copied nothing, and its secrets must not stay.
pub(super) async fn delete(app: &AppState, access: Access, job: Uuid) -> Result<(), Failure> {
    let store = &app.store;
    let work = async {
        if store.job(access, job).await?.status == JobStatus::PreFlight {
            // No edit is possible there. The job is new, so this scan is its first one.
            let interrupted = ErrorCode::new("engine:interrupted");
            let mut tx = store.pool().begin().await?;
            control::finish_preflight(&mut tx, job, 1, Err(&interrupted)).await?;
            tx.commit().await?;
        }
        // Back to Draft: `discard` only cancels a job that waits for its approval.
        store.set_mode(access, job, Mode::Migrate).await?;
        store.discard(access, job).await
    };
    let failed = match timeout(DELETE, work).await {
        Ok(Ok(()) | Err(StoreError::NotFound)) => return Ok(()),
        Ok(Err(error)) => Failure::from(error),
        Err(_) => Failure::new(Exit::Connection, "The database does not answer."),
    };
    let text = format!(
        "Migration {job} and its stored secrets could not be deleted. They are deleted after 30 days. {}",
        failed.text
    );
    Err(Failure::new(failed.exit, text))
}

#[cfg(test)]
mod tests {
    use emaigrator_connectors::BaseUrls;
    use emaigrator_testkit::database;
    use sqlx::ConnectOptions;

    use super::*;
    use crate::{build::build, settings::load_from};

    #[tokio::test]
    async fn work_that_a_server_has_done_is_no_error() {
        let url = database().await.connect_options().to_url_lossy();
        let env = [
            ("EMAIGRATOR_DATABASE__URL", url.as_str()),
            (
                "EMAIGRATOR_SECRETS__MASTER_KEY",
                "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
            ),
        ];
        let env = env.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let settings = load_from(None, env).unwrap();
        let app = build(settings, BaseUrls::default()).await.unwrap();
        app.store.migrate().await.unwrap();
        let tenant = app.store.install_tenant().await.unwrap();
        let job = create(&app, Access::Tenant(tenant)).await.unwrap();
        // Not in `PreFlight` or `Running`, so nothing is left to do.
        let ended = run_job(&app, job, &CancellationToken::new()).await;
        assert_eq!(ended.unwrap(), JobStatus::Draft);
    }
}
