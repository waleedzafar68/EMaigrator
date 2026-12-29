//! `emaigrator preflight`, and the job that a profile makes until its scan has ended.

use std::time::Duration;

use emaigrator_core::{
    Access, ErrorCode, IssueType, JobStatus, Mode, Plan, ProviderId, Severity, Side,
};
use emaigrator_engine::{Mailbox, NewConnection, Pair, Scope, StoreError, control};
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
    prompt::{secret, source_secrets},
};

/// For the last words to the database after an error or Ctrl+C. A silent connection must not hold the program.
pub(super) const LAST_WORDS: Duration = Duration::from_secs(10);

pub async fn command(context: Context<'_, '_>) -> Result<Exit, Failure> {
    let mut wanted = Wanted::read(context.options.profile.as_deref())?;
    let (settings, _telemetry) = context.settings()?;
    let secrets = wanted.secrets(context.console, &context.stop).await?;
    let (app, access) = context.migrated(settings).await?;
    let job = create(&app, access).await?;
    let stop = &context.stop;
    let scanned = scan(context.console, &app, access, job, wanted, secrets, stop).await;
    let printed = scanned.and_then(|(_, plan)| {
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

    /// The secrets of both connections. Each other mailbox with a password of its own gets it into its pair.
    pub async fn secrets(
        &mut self,
        console: &mut Console<'_>,
        stop: &CancellationToken,
    ) -> Result<[SecretString; 2], Failure> {
        let Self { from, to, scope } = self;
        let sources: Vec<_> = scope.pairs.iter().map(|pair| pair.source.clone()).collect();
        let account = from.account.as_str();
        let has_own = |pair: &&mut Pair| {
            let same = pair.source.as_str().eq_ignore_ascii_case(account);
            from.auth.one_secret_per_mailbox() && !same
        };
        let own: Vec<_> = scope.pairs.iter_mut().filter(has_own).collect();
        let mut of = vec![from.account.clone()];
        of.extend(own.iter().map(|pair| pair.source.clone()));
        let how = (from.spec.provider(), from.auth);
        let mut found = source_secrets(console, stop, how, &sources, &of).await?;
        let connection = found.remove(0);
        for (pair, secret) in own.into_iter().zip(found) {
            pair.source_secret = Some(secret);
        }
        let dest = secret(console, stop, to.side, to.spec.provider(), to.auth).await?;
        Ok([connection, dest])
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
    console: &mut Console<'_>,
    app: &AppState,
    access: Access,
    job: Uuid,
    wanted: Wanted,
    secrets: [SecretString; 2],
    stop: &CancellationToken,
) -> Result<(i32, Plan), Failure> {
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
        (JobStatus::AwaitingApproval, Some(mut plan)) => {
            name_mailboxes(&mut plan, &store.mailboxes(access, job).await?);
            Ok((found.preflight_no, plan))
        }
        (JobStatus::PreFlight, _) => Err(Failure::cancelled()),
        (JobStatus::Draft, _) => {
            // The caller deletes the job, and with it these errors.
            let mailboxes = store.mailboxes(access, job).await?;
            if mailboxes.len() > 1 {
                note_errors(console, &mailboxes);
            }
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

/// Puts the old address before each issue of one mailbox, when the job has several.
fn name_mailboxes(plan: &mut Plan, mailboxes: &[Mailbox]) {
    if mailboxes.len() < 2 {
        return;
    }
    for issue in &mut plan.issues {
        // The text of these two names all its mailboxes.
        let is_shared = matches!(
            issue.issue_type,
            IssueType::ScopeNotFound | IssueType::SharedDestination
        );
        let of = mailboxes.iter().find(|one| one.id == issue.mailbox_id);
        if let (Some(mailbox), false) = (of, is_shared) {
            issue.description = format!("{}: {}", mailbox.source.as_str(), issue.description);
        }
    }
}

/// One line for each mailbox with an error.
pub(super) fn note_errors(console: &mut Console<'_>, mailboxes: &[Mailbox]) {
    for mailbox in mailboxes {
        if let Some(code) = &mailbox.error_code {
            console.note(&format!("{}: {}", mailbox.source.as_str(), explained(code)));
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
    let failed = match timeout(LAST_WORDS, work).await {
        // Cancelled before its first run: its secrets went with that.
        Ok(Ok(()) | Err(StoreError::NotFound | StoreError::InvalidState(JobStatus::Cancelled))) => {
            return Ok(());
        }
        // The approval arrived, only its answer was lost.
        Ok(Err(StoreError::InvalidState(JobStatus::Running))) => {
            let text = format!("Go on with: emaigrator resume --id {job}");
            return Err(Failure::new(Exit::Cancelled, text));
        }
        Ok(Err(error)) => Failure::from(error),
        Err(_) => Failure::new(Exit::Connection, "The database does not answer."),
    };
    let text = format!(
        "Migration {job} could not be deleted, and its secrets may still be stored. The first run that starts 30 \
         days from now or later deletes them. {}",
        failed.text
    );
    Err(Failure::new(failed.exit, text))
}

#[cfg(test)]
mod tests {
    use super::{super::tests::app, *};

    #[tokio::test]
    async fn work_that_a_server_has_done_is_no_error() {
        let (app, _, job) = app().await;
        // Not in `PreFlight` or `Running`, so nothing is left to do.
        let ended = run_job(&app, job, &CancellationToken::new()).await;
        assert_eq!(ended.unwrap(), JobStatus::Draft);
    }

    #[tokio::test]
    async fn a_job_that_cannot_be_deleted_is_told_as_it_is() {
        let (app, access, job) = app().await;
        let becomes = async |status: &str| {
            let change = sqlx::query("update jobs set status = $1, run_no = 1");
            change.bind(status).execute(app.store.pool()).await.unwrap();
            delete(&app, access, job).await.map_err(|told| told.text)
        };
        // Nothing of it is left to tell about.
        assert_eq!(becomes("Cancelled").await, Ok(()));
        let next = format!("Go on with: emaigrator resume --id {job}");
        assert_eq!(becomes("Running").await, Err(next));
        let text = format!(
            "Migration {job} could not be deleted, and its secrets may still be stored. The first run that starts 30 days \
             from now or later deletes them."
        );
        let told = becomes("Paused").await.unwrap_err();
        assert!(told.starts_with(&text), "{told}");
        app.store.pool().close().await;
        let told = delete(&app, access, job).await.unwrap_err().text;
        assert!(told.starts_with(&text), "{told}");
    }
}
