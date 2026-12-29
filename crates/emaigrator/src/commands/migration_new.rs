//! `emaigrator migration new`

use std::{
    fs::OpenOptions,
    io::{ErrorKind, Write},
    path::Path,
};

use crate::{
    cli::{Exit, Failure},
    output::Console,
    profile::full,
};

const STARTER: &str = r#"{
  "storeSubjects": false,
  "from": {
    "provider": "imap",
    "auth": "ImapBasic",
    "settings": { "preset": "workmail", "region": "us-east-1", "accountEmail": "user@old.example.com" }
  },
  "to": {
    "provider": "graph",
    "auth": "GraphAppOAuth",
    "settings": {
      "tenantId": "00000000-0000-0000-0000-000000000000",
      "clientId": "00000000-0000-0000-0000-000000000000",
      "accountEmail": "user@new.example.com"
    }
  },
  "scope": {
    "isBatch": false,
    "pairs": [ { "sourceMailbox": "user@old.example.com", "destMailbox": "user@new.example.com" } ]
  }
}
"#;

/// Reads no settings.
pub fn command(
    console: &mut Console<'_>,
    path: Option<&Path>,
    force: bool,
) -> Result<Exit, Failure> {
    let Some(path) = path else {
        return Err(Failure::config(
            "migration new requires --profile <path> (where to write the profile).",
        ));
    };
    let shown = full(path);
    write(path, force).map_err(|error| {
        Failure::config(if error.kind() == ErrorKind::AlreadyExists {
            format!("Refusing to overwrite existing profile '{shown}'. Use --force to replace it.")
        } else {
            format!("Could not write profile: {error}")
        })
    })?;
    let rights = if cfg!(unix) {
        " (owner-only permissions)."
    } else {
        ". On Windows EMaigrator does not change who can read the file."
    };
    console.note(&format!(
        "Created starter profile at '{shown}'{rights} Pass secrets at run time via \
         EMAIGRATOR_SECRET_FROM/_TO or the prompt."
    ));
    Ok(Exit::Success)
}

fn write(path: &Path, force: bool) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true);
    if force {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // The mode above is only for a new file.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(STARTER.as_bytes())
}
