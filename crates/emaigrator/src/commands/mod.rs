//! One file for each command, and what several of them need.

pub mod connect_test;
pub mod health;
pub mod migrate;
pub mod migration_new;
pub mod preflight;
pub mod report;
pub mod run;
pub mod serve;
pub mod status;

use std::path::PathBuf;

use emaigrator_connectors::BaseUrls;
use emaigrator_core::{Access, ErrorCode, Settings};
use emaigrator_engine::{Job, SecretError, Store, StoreError};
use emaigrator_server::AppState;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    build::{self, BuildError, build},
    cli::{Command, ConnectCommand, Exit, Failure, MigrationCommand, Options},
    output::{Console, Numbers, explained},
    settings,
    telemetry::{self, Telemetry},
};

/// What `cli::run` hands to a command.
pub struct Context<'a, 'c> {
    pub options: Options,
    pub urls: BaseUrls,
    pub console: &'a mut Console<'c>,
    pub stop: CancellationToken,
}

pub async fn dispatch(
    command: Command,
    options: Options,
    urls: BaseUrls,
    console: &mut Console<'_>,
    stop: CancellationToken,
) -> Result<Exit, Failure> {
    let context = Context {
        options,
        urls,
        console,
        stop,
    };
    // Boxed, so that this future does not hold room for the largest one.
    match command {
        Command::Serve => Box::pin(serve::command(context)).await,
        Command::Health => health::command(context).await,
        Command::Migrate => Box::pin(migrate::command(context)).await,
        Command::Migration(MigrationCommand::New { force }) => {
            migration_new::command(context.console, context.options.profile.as_deref(), force)
        }
        Command::Connect(ConnectCommand::Test { side }) => {
            Box::pin(connect_test::command(context, side.into())).await
        }
        Command::Preflight => Box::pin(preflight::command(context)).await,
        Command::Run {
            id: None,
            accept_fixes,
        } => Box::pin(run::from_profile(context, accept_fixes)).await,
        Command::Run { id: Some(id), .. } | Command::Resume { id } => {
            Box::pin(run::by_id(context, id, run::Again::Rerun)).await
        }
        Command::Reconcile { id } => Box::pin(run::by_id(context, id, run::Again::Reconcile)).await,
        Command::Status { id } => Box::pin(status::command(context, id)).await,
        Command::Report { id, out } => Box::pin(report::command(context, id, out)).await,
    }
}

impl Context<'_, '_> {
    /// The settings and the log. Keep the guard until the command has ended.
    fn settings(&self) -> Result<(Settings, Telemetry), Failure> {
        self.settings_with(|settings| {
            // A server on the same computer uses the same file, and has the port already.
            settings.telemetry.metrics_listen = None;
        })
    }

    /// `change`: before the log is set up.
    fn settings_with(
        &self,
        change: impl FnOnce(&mut Settings),
    ) -> Result<(Settings, Telemetry), Failure> {
        let named = || std::env::var_os("EMAIGRATOR_CONFIG").filter(|path| !path.is_empty());
        let file = self.options.config.clone();
        let mut settings =
            settings::load(file.or_else(|| named().map(PathBuf::from))).map_err(|errors| {
                let errors: Vec<_> = errors.iter().map(ToString::to_string).collect();
                Failure::config(errors.join("; "))
            })?;
        change(&mut settings);
        let telemetry = telemetry::init(&settings.telemetry, self.options.verbose);
        Ok((settings, telemetry.map_err(Failure::config)?))
    }

    async fn build(&self, settings: Settings) -> Result<AppState, Failure> {
        let built = async { Ok(build(settings, self.urls.clone()).await?) };
        unless(&self.stop, built).await
    }

    /// For the commands that may change the schema: the parts, and the one tenant of the install.
    async fn migrated(&self, settings: Settings) -> Result<(AppState, Access), Failure> {
        let app = self.build(settings).await?;
        unless(&self.stop, migrate::migrate(&app.store)).await?;
        let access = self.tenant(&app.store).await?;
        Ok((app, access))
    }

    /// For the commands that only read.
    async fn current(&self, settings: &Settings) -> Result<(Store, Access), Failure> {
        let opened = async {
            let store = build::reader(settings).await?;
            store.ready().await?;
            Ok(store)
        };
        let store = unless(&self.stop, opened).await?;
        let access = self.tenant(&store).await?;
        Ok((store, access))
    }

    async fn tenant(&self, store: &Store) -> Result<Access, Failure> {
        let tenant = async { Ok(store.install_tenant().await?) };
        Ok(Access::Tenant(unless(&self.stop, tenant).await?))
    }
}

/// Drops the work when Ctrl+C comes first. Not for a run: `run_job` ends itself, and gives its lease back.
async fn unless<T>(
    stop: &CancellationToken,
    work: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    let ended = stop.run_until_cancelled(work).await;
    ended.unwrap_or_else(|| Err(Failure::cancelled()))
}

async fn find(store: &Store, access: Access, id: Uuid) -> Result<Job, Failure> {
    store.job(access, id).await.map_err(|error| match error {
        StoreError::NotFound => Failure::config(format!("No migration with id {id}.")),
        error => error.into(),
    })
}

/// The state of a job, and the sums over its mailboxes.
async fn numbers(store: &Store, access: Access, id: Uuid) -> Result<Numbers, Failure> {
    let status = find(store, access, id).await?.status;
    let mailboxes = store.mailboxes(access, id).await?;
    let sum = |of: fn(&emaigrator_engine::Counts) -> i32| -> i64 {
        mailboxes
            .iter()
            .map(|mailbox| i64::from(of(&mailbox.counts)))
            .sum()
    };
    let (migrated, skipped, failed) = (sum(|c| c.migrated), sum(|c| c.skipped), sum(|c| c.failed));
    Ok(Numbers {
        id,
        status,
        migrated,
        skipped,
        failed,
        pending: sum(|c| c.total) - migrated - skipped - failed,
    })
}

impl From<BuildError> for Failure {
    fn from(error: BuildError) -> Self {
        match error {
            BuildError::Database(text) => Self::new(Exit::Connection, text),
            other => Self::config(other.to_string()),
        }
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Database(error) => Self::new(Exit::Connection, build::database(&error)),
            // As the test of a connection says it.
            StoreError::Secret(SecretError::Unavailable) => {
                let code = ErrorCode::new("engine:key-service");
                Self::new(Exit::Connection, explained(&code))
            }
            // Names its setting itself.
            StoreError::Secret(SecretError::Config(text)) => Self::config(text),
            StoreError::Secret(error) => Self::config(format!("secrets: {error}")),
            StoreError::InvalidState(status) => {
                Self::config(format!("Not possible: the migration is {status:?}."))
            }
            StoreError::NotReady("SCHEMA_OUT_OF_DATE") => {
                Self::new(Exit::Connection, "Run emaigrator migrate.")
            }
            StoreError::NotReady("DOTNET_DATABASE") => Self::config(
                "This database belongs to an older version of the program, which cannot be continued. \
                 This version needs an empty database.",
            ),
            StoreError::NotReady("DATA_DELETED") => {
                Self::config("The records of this migration were deleted. Start a new one.")
            }
            other => Self::config(format!("Not possible: {other}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_testkit::database;
    use sqlx::ConnectOptions;

    use super::{preflight::create, *};

    #[test]
    fn a_key_service_that_is_away_is_no_wrong_setting() {
        let away = Failure::from(StoreError::Secret(SecretError::Unavailable));
        assert_eq!(away.exit, Exit::Connection);
        assert!(away.text.contains("Azure Key Vault"), "{}", away.text);
        let named = SecretError::Config("secrets.key_url: refused".into());
        let named = Failure::from(StoreError::Secret(named));
        assert_eq!(named.exit, Exit::Config);
        assert_eq!(named.text, "secrets.key_url: refused");
    }

    /// The parts on a database of their own, and a new job.
    pub async fn app() -> (AppState, Access, Uuid) {
        let url = database().await.connect_options().to_url_lossy();
        let env = [
            ("EMAIGRATOR_DATABASE__URL", url.as_str()),
            (
                "EMAIGRATOR_SECRETS__MASTER_KEY",
                "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
            ),
        ];
        let env = env.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let settings = settings::load_from(None, env).unwrap();
        let app = build(settings, BaseUrls::default()).await.unwrap();
        app.store.migrate().await.unwrap();
        let access = Access::Tenant(app.store.install_tenant().await.unwrap());
        let job = create(&app, access).await.unwrap();
        (app, access, job)
    }
}
