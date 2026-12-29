//! The arguments, the exit codes and what every command shares. Everything but `main`.

use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    time::Duration,
};

use clap::{Parser, Subcommand, ValueEnum};
use emaigrator_connectors::BaseUrls;
use emaigrator_core::Side;
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::{signal::ctrl_c, time::sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{commands, output::Console};

/// Published numbers. Never renumber.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Exit {
    Success = 0,
    /// Only `health`.
    Unhealthy = 1,
    Usage = 2,
    /// A mail server, or the database.
    Connection = 3,
    PreflightBlocked = 4,
    Failed = 5,
    Partial = 6,
    /// Settings or profile.
    Config = 7,
    Cancelled = 130,
}

/// The end of a command that did not work, with the text for a person.
#[derive(Debug)]
pub struct Failure {
    pub exit: Exit,
    pub text: String,
}

impl Failure {
    pub fn new(exit: Exit, text: impl Into<String>) -> Self {
        let text = text.into();
        Self { exit, text }
    }

    pub fn config(text: impl Into<String>) -> Self {
        Self::new(Exit::Config, text)
    }

    /// `run` below adds the text, which names the command.
    pub fn cancelled() -> Self {
        Self::new(Exit::Cancelled, "")
    }
}

#[derive(Parser, Debug)]
#[command(name = "emaigrator", bin_name = "emaigrator", version)]
#[command(about = "emaigrator — non-destructive, idempotent, resumable email migration.")]
pub struct Cli {
    #[command(flatten)]
    pub options: Options,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(clap::Args, Debug)]
pub struct Options {
    /// The settings file. Else the one that `EMAIGRATOR_CONFIG` names.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// The profile: a JSON file with both connections and the scope.
    #[arg(long, short, global = true, value_name = "PATH")]
    pub profile: Option<PathBuf>,
    /// Write the result as JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Write a detailed log to standard error.
    #[arg(long, short, global = true)]
    pub verbose: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Bring the database up to date, then serve the web app and run the migrations.
    Serve,
    /// Ask the server on this computer how it is. Exit code 0: well, 1: not well, or no answer.
    Health,
    /// Bring the database up to date.
    Migrate,
    /// Work with profiles.
    #[command(subcommand)]
    Migration(MigrationCommand),
    /// Work with connections.
    #[command(subcommand)]
    Connect(ConnectCommand),
    /// Look for problems before a run. Copies nothing.
    Preflight,
    /// Copy the mail of the profile, or go on with a migration.
    Run {
        /// Go on with this migration, as `resume` does.
        #[arg(long)]
        id: Option<Uuid>,
        /// Take the recommended action for each problem that the pre-flight finds.
        #[arg(long, conflicts_with = "id")]
        accept_fixes: bool,
    },
    /// Go on with a paused or stopped migration, or run a finished one again.
    Resume {
        #[arg(long)]
        id: Uuid,
    },
    /// Compare with the destination and copy what is missing there.
    Reconcile {
        #[arg(long)]
        id: Uuid,
    },
    /// Show the state of a migration.
    Status {
        #[arg(long)]
        id: Uuid,
    },
    /// Write one line for each message as CSV. A value that begins with =, +, - or @ gets a ' in front, so that a
    /// spreadsheet does not run it.
    Report {
        #[arg(long)]
        id: Uuid,
        /// The file to write. Else standard output.
        #[arg(long, short, value_name = "FILE")]
        out: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum MigrationCommand {
    /// Write a starter profile to the path of `--profile`.
    New {
        /// Replace a file that is there.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConnectCommand {
    /// Sign in at one side of the profile.
    Test {
        #[arg(long)]
        side: SideName,
    },
}

#[derive(Clone, Copy, ValueEnum, Debug)]
pub enum SideName {
    From,
    To,
}

impl From<SideName> for Side {
    fn from(name: SideName) -> Self {
        match name {
            SideName::From => Self::From,
            SideName::To => Self::To,
        }
    }
}

/// `args`: with the name of the program. `urls`: `BaseUrls::default()` in `main`. Returns the exit code.
pub async fn run<'a>(
    args: Vec<OsString>,
    urls: BaseUrls,
    out: &'a mut (dyn Write + Send),
    err: &'a mut (dyn Write + Send),
    stop: CancellationToken,
) -> u8 {
    let Cli { options, command } = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            // `--help` and `--version` are errors to `clap` too.
            let (to, exit) = if error.use_stderr() {
                (err, Exit::Usage)
            } else {
                (out, Exit::Success)
            };
            // Nobody is left to tell when this fails.
            let _ = write!(to, "{}", error.render());
            return exit as u8;
        }
    };
    let json = options.json;
    let mut console = Console {
        out,
        err,
        json,
        written: false,
    };
    let cancelled = match command {
        Command::Run { .. } | Command::Resume { .. } => "Run cancelled.",
        Command::Reconcile { .. } => "Reconcile cancelled.",
        _ => "Cancelled.",
    };
    match commands::dispatch(command, options, urls, &mut console, stop).await {
        Ok(exit) => exit as u8,
        Err(Failure { exit, text }) => {
            let text = if exit == Exit::Cancelled {
                cancelled
            } else {
                &text
            };
            console.error(text);
            exit as u8
        }
    }
}

/// Longer than the engine needs to give its leases back (25 s), and a delete after it. `serve` needs no more.
const LAST_WAIT: Duration = Duration::from_secs(40);
const _: () = assert!(LAST_WAIT.as_secs() > 25 && LAST_WAIT.as_secs() < 180);

const FORCED: &str = "Stopped at once, nothing was cleaned up. The migration and its stored secrets may still be in the \
                      database. If neither you nor a server goes on with it, the first run that starts 30 days from now or later deletes the secrets.";

/// Fires at Ctrl+C, and on Unix at SIGTERM. A second one, or a program that has not stopped after `LAST_WAIT`, ends the
/// process.
pub fn stop_on_signal() -> CancellationToken {
    stop_on_signal_after(LAST_WAIT)
}

/// `stop_on_signal` with a wait of its own, for a test.
#[doc(hidden)]
pub fn stop_on_signal_after(last_wait: Duration) -> CancellationToken {
    let stop = CancellationToken::new();
    let fired = stop.clone();
    tokio::spawn(async move {
        if asked_to_stop().await.is_err() {
            return;
        }
        fired.cancel();
        tokio::select! {
            _ = asked_to_stop() => {}
            () = sleep(last_wait) => {}
        }
        let _ = writeln!(io::stderr(), "{FORCED}");
        std::process::exit(i32::from(Exit::Cancelled as u8));
    });
    stop
}

/// Not at SIGHUP: a handler would undo `nohup`.
async fn asked_to_stop() -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            pressed = ctrl_c() => pressed,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    ctrl_c().await
}
