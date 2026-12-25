//! The secrets of both sides: from the environment, or a question on the terminal. Never from an argument.

use std::{
    io::{self, ErrorKind, IsTerminal},
    path::Path,
};

use emaigrator_core::{AuthMethod, ProviderId, Side};
use secrecy::SecretString;
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use crate::{cli::Failure, output::Console};

/// Ctrl+C at the question ends with `Failure::cancelled`.
///
/// shortcut: a SIGINT or SIGTERM from another program at the question leaves the terminal without echo, until `rpassword` can stop
/// reading.
pub async fn secret(
    console: &mut Console<'_>,
    stop: &CancellationToken,
    side: Side,
    provider: ProviderId,
    auth: AuthMethod,
) -> Result<SecretString, Failure> {
    let (variable, name) = match side {
        Side::From => ("EMAIGRATOR_SECRET_FROM", "From"),
        Side::To => ("EMAIGRATOR_SECRET_TO", "To"),
    };
    // `settings::load` has refused a value that is not text.
    let mut value = std::env::var(variable).unwrap_or_default();
    if value.is_empty() {
        // `rpassword` opens the terminal itself, so a script would wait for ever.
        if !io::stdin().is_terminal() {
            let text = format!("No secret for {name}: set {variable}, or start in a terminal.");
            return Err(Failure::config(text));
        }
        let provider = format!("{provider:?}").to_lowercase();
        let question = format!("Secret for {name} ({provider}/{auth:?}): ");
        let answer = ask(console, &question, rpassword::read_password);
        value = match stop.run_until_cancelled(answer).await {
            None => return Err(Failure::cancelled()),
            Some(Err(error)) if error.kind() == ErrorKind::Interrupted => {
                return Err(Failure::cancelled());
            }
            Some(answer) => answer.map_err(|_| {
                Failure::config(format!(
                    "The terminal gave no secret for {name}. Try again, or set {variable}."
                ))
            })?,
        };
    }
    if auth == AuthMethod::GmailServiceAccountDwd {
        value = key_file(value)
            .map_err(|problem| Failure::config(format!("The secret for {name} {problem}.")))?;
    }
    Ok(value.into())
}

/// An empty answer is asked again.
async fn ask(
    console: &mut Console<'_>,
    question: &str,
    read: fn() -> io::Result<String>,
) -> io::Result<String> {
    loop {
        let _ = write!(console.err, "{question}");
        let _ = console.err.flush();
        let answer = spawn_blocking(read).await.map_err(io::Error::other)??;
        if !answer.is_empty() {
            return Ok(answer);
        }
    }
}

/// The key of a service account: the JSON itself, or the path of its file. The error does not repeat the value.
pub fn key_file(value: String) -> Result<String, &'static str> {
    if value.trim_start().starts_with('{') {
        return Ok(value);
    }
    std::fs::read_to_string(Path::new(&value))
        .map_err(|_| "is neither the JSON of a key nor the path of a file that can be read")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn an_empty_answer_is_asked_again() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let read = || {
            let first = ASKED.fetch_add(1, Ordering::Relaxed) == 0;
            Ok(if first { "" } else { "hunter2" }.to_owned())
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut console = Console {
            out: &mut out,
            err: &mut err,
            json: false,
            written: false,
        };
        assert_eq!(
            ask(&mut console, "Secret: ", read).await.unwrap(),
            "hunter2"
        );
        assert_eq!(err, b"Secret: Secret: ");
        assert_eq!(String::from_utf8_lossy(&out), "");
    }
}
