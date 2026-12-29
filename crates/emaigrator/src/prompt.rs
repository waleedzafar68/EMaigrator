//! The secrets of both sides: from the environment, or a question on the terminal. Never from an argument.

use std::{
    collections::{HashMap, HashSet},
    io::{self, ErrorKind, IsTerminal},
    path::Path,
};

use emaigrator_core::{Account, AuthMethod, ProviderId, Side};
use secrecy::SecretString;
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use crate::{cli::Failure, output::Console, profile::Fields};

const FROM: &str = "EMAIGRATOR_SECRET_FROM";

/// One secret for each account in `of`, in its order. `all`: every source account of the migration.
/// Where each has its own password and there is more than one, the variable is a JSON object from address to password.
pub async fn source_secrets(
    console: &mut Console<'_>,
    stop: &CancellationToken,
    (provider, auth): (ProviderId, AuthMethod),
    all: &[Account],
    of: &[Account],
) -> Result<Vec<SecretString>, Failure> {
    let known: HashSet<_> = all.iter().map(folded).collect();
    if known.len() <= 1 || !auth.one_secret_per_mailbox() {
        let secret = secret(console, stop, Side::From, provider, auth).await?;
        return Ok(vec![secret; of.len()]);
    }
    let value = std::env::var(FROM).unwrap_or_default();
    if !value.is_empty() {
        return passwords(&value, &known, of).map_err(Failure::config);
    }
    if !io::stdin().is_terminal() {
        return Err(Failure::config(format!(
            "No password for {}. Set {FROM} to a JSON object with the password of each source address, or start in a \
             terminal.",
            some(of)
        )));
    }
    ask_each(console, stop, of, rpassword::read_password).await
}

/// CONTRACTS section 3, "Same address".
fn folded(account: &Account) -> String {
    account.as_str().to_ascii_lowercase()
}

/// No error shows a part of the text: an address and its password may have changed places.
fn passwords(
    text: &str,
    known: &HashSet<String>,
    of: &[Account],
) -> Result<Vec<SecretString>, String> {
    let Ok(Fields(entries)) = serde_json::from_str::<Fields<String>>(text) else {
        return Err(format!(
            "{FROM} must be a JSON object here, from each source address to its password as a text. Passwords are \
             needed for {}.",
            some(of)
        ));
    };
    let mut found = HashMap::new();
    for (place, (address, password)) in (1..).zip(entries) {
        let address = address.trim().to_ascii_lowercase();
        if !known.contains(&address) {
            return Err(format!(
                "Entry {place} of {FROM} is for an address that is no source mailbox of this migration."
            ));
        }
        if found.insert(address, password).is_some() {
            return Err(format!(
                "Entry {place} of {FROM} is for an address that is there twice."
            ));
        }
    }
    let has_none = |account: &&Account| found.get(&folded(account)).is_none_or(String::is_empty);
    let missing: Vec<_> = of.iter().filter(has_none).cloned().collect();
    if !missing.is_empty() {
        return Err(format!("{FROM} has no password for {}.", some(&missing)));
    }
    let own = of.iter().filter_map(|account| found.get(&folded(account)));
    Ok(own.map(|password| password.as_str().into()).collect())
}

/// The first three, and how many more.
fn some(accounts: &[Account]) -> String {
    let named: Vec<_> = accounts.iter().take(3).map(Account::as_str).collect();
    match accounts.len() - named.len() {
        0 => named.join(", "),
        more => format!("{} and {more} more", named.join(", ")),
    }
}

async fn ask_each(
    console: &mut Console<'_>,
    stop: &CancellationToken,
    of: &[Account],
    read: fn() -> io::Result<String>,
) -> Result<Vec<SecretString>, Failure> {
    let mut answers = Vec::with_capacity(of.len());
    for account in of {
        let address = account.as_str();
        let question = format!("Password for {address}: ");
        let answer = answer(console, stop, &question, read).await?;
        answers.push(answer.map_err(|_| none_for(address, FROM))?.into());
    }
    Ok(answers)
}

/// Ctrl+C at the question ends with `Failure::cancelled`.
///
/// shortcut: a SIGINT or SIGTERM from another program at the question leaves the terminal without echo, until `rpassword` can stop
/// reading.
async fn answer(
    console: &mut Console<'_>,
    stop: &CancellationToken,
    question: &str,
    read: fn() -> io::Result<String>,
) -> Result<io::Result<String>, Failure> {
    match stop.run_until_cancelled(ask(console, question, read)).await {
        None => Err(Failure::cancelled()),
        Some(Err(error)) if error.kind() == ErrorKind::Interrupted => Err(Failure::cancelled()),
        Some(answer) => Ok(answer),
    }
}

fn none_for(name: &str, variable: &str) -> Failure {
    Failure::config(format!(
        "The terminal gave no secret for {name}. Try again, or set {variable}."
    ))
}

pub async fn secret(
    console: &mut Console<'_>,
    stop: &CancellationToken,
    side: Side,
    provider: ProviderId,
    auth: AuthMethod,
) -> Result<SecretString, Failure> {
    let (variable, name) = match side {
        Side::From => (FROM, "From"),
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
        let answer = answer(console, stop, &question, rpassword::read_password).await?;
        value = answer.map_err(|_| none_for(name, variable))?;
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

    use secrecy::ExposeSecret;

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

    #[tokio::test]
    async fn each_mailbox_is_asked_for_by_its_address() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let read = || Ok(format!("pw-{}", ASKED.fetch_add(1, Ordering::Relaxed)));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut console = Console {
            out: &mut out,
            err: &mut err,
            json: false,
            written: false,
        };
        let of = ["b@old.example.com", "c@old.example.com"].map(|a| Account::parse(a).unwrap());
        let stop = CancellationToken::new();
        let answers = ask_each(&mut console, &stop, &of, read).await.unwrap();
        let answers: Vec<_> = answers.iter().map(ExposeSecret::expose_secret).collect();
        assert_eq!(answers, ["pw-0", "pw-1"]);
        let asked = "Password for b@old.example.com: Password for c@old.example.com: ";
        assert_eq!(String::from_utf8(err).unwrap(), asked);
        assert_eq!(out, b"");
    }

    #[test]
    fn an_error_names_three_mailboxes_and_counts_the_others() {
        let all = ["a@x", "b@x", "c@x", "d@x", "e@x"].map(|a| Account::parse(a).unwrap());
        let known = all.iter().map(folded).collect();
        let refused = passwords(r#"{"a@x":"pw"}"#, &known, &all).unwrap_err();
        let text = "EMAIGRATOR_SECRET_FROM has no password for b@x, c@x, d@x and 1 more.";
        assert_eq!(refused, text);
    }
}
