//! Loads the settings: the defaults, then the file, then the environment.

use std::{
    ffi::OsString,
    net::IpAddr,
    path::{Path, PathBuf},
};

use config::{Config, ConfigError, File, FileFormat, Source, Value};
use emaigrator_core::{AiSettings, Settings, SettingsError};
use secrecy::ExposeSecret;

const PREFIX: &str = "EMAIGRATOR_";
/// Variables with the prefix that are not settings (CONTRACTS section 8).
const NOT_SETTINGS: [&str; 5] = ["CONFIG", "SECRET_FROM", "SECRET_TO", "IMAGE", "VERSION"];
const LISTS: [&str; 4] = [
    "trusted_proxies",
    "secrets.previous_keys",
    "imap.allowed_private_hosts",
    "imap.allowed_ports",
];
/// The names `sqlx-postgres` 0.9.1 reads from `database.url` (`options/parse.rs`), besides
/// `options[...]`. It logs any other with its value.
const DATABASE_PARAMETERS: [&str; 18] = [
    "sslmode",
    "ssl-mode",
    "sslrootcert",
    "ssl-root-cert",
    "ssl-ca",
    "sslcert",
    "ssl-cert",
    "sslkey",
    "ssl-key",
    "statement-cache-capacity",
    "host",
    "hostaddr",
    "port",
    "dbname",
    "user",
    "password",
    "application_name",
    "options",
];

/// Reads `file`, if one is given, and the environment. Names the key in every error, never the value.
#[allow(clippy::needless_pass_by_value)]
pub fn load(file: Option<PathBuf>) -> Result<Settings, Vec<SettingsError>> {
    load_from(file.as_deref(), text_env(std::env::vars_os())?)
}

/// `std::env::vars` panics on a value that is not text, and prints it.
fn text_env(
    vars: impl Iterator<Item = (OsString, OsString)>,
) -> Result<Vec<(String, String)>, Vec<SettingsError>> {
    let mut text = Vec::new();
    for (name, value) in vars {
        let name = name.to_string_lossy().into_owned();
        match value.into_string() {
            Ok(value) => text.push((name, value)),
            Err(_) if name.starts_with(PREFIX) => {
                return Err(vec![error(name, "is not valid text")]);
            }
            Err(_) => {}
        }
    }
    Ok(text)
}

/// `load` with the environment as an argument, for tests.
pub fn load_from(
    file: Option<&Path>,
    env: impl IntoIterator<Item = (String, String)>,
) -> Result<Settings, Vec<SettingsError>> {
    let mut builder = Config::builder();
    if let Some(path) = file {
        // Read here, so that the library never looks for other names like the one given.
        let text = std::fs::read_to_string(path).map_err(|e| {
            let problem = format!("{} cannot be read: {}", path.display(), e.kind());
            vec![error("settings file", problem)]
        })?;
        let source = File::from_str(&text, FileFormat::Toml);
        // `config` reads such a key at the top of the file as a path: a second place for a setting.
        let paths: Vec<SettingsError> = source
            .collect()
            .map_err(|e| vec![describe(e)])?
            .into_keys()
            .filter(|key| key.contains(['.', '[']))
            .map(|key| error(key, "is not a setting"))
            .collect();
        if !paths.is_empty() {
            return Err(paths);
        }
        builder = builder.add_source(source);
    }
    // Not `config::Environment`: it turns the password `00123` into a number.
    for (variable, value) in env {
        let Some(name) = variable.strip_prefix(PREFIX) else {
            continue;
        };
        if value.is_empty() || NOT_SETTINGS.contains(&name) {
            continue;
        }
        let unknown = || vec![error(variable.clone(), "is not a setting")];
        // One spelling for each setting, or the later of two variables wins without a word.
        let plain = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
        if name.is_empty() || !name.chars().all(plain) {
            return Err(unknown());
        }
        let key = name.to_ascii_lowercase().replace("__", ".");
        let value = if LISTS.contains(&key.as_str()) {
            let items = value.split(',').map(str::trim);
            Value::from(items.filter(|item| !item.is_empty()).collect::<Vec<_>>())
        } else {
            Value::from(value)
        };
        builder = builder.set_override(&key, value).map_err(|_| unknown())?;
    }
    let mut settings: Settings = builder
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|e| vec![describe(e)])?;
    let errors = check(&mut settings);
    if errors.is_empty() {
        Ok(settings)
    } else {
        Err(errors)
    }
}

fn error(key: impl Into<String>, problem: impl Into<String>) -> SettingsError {
    SettingsError {
        key: key.into(),
        problem: problem.into(),
    }
}

/// Built from the kind of the error. The text of a `ConfigError` repeats the value.
fn describe(from: ConfigError) -> SettingsError {
    match from {
        // The first line of a TOML error names the place; the lines after it quote the file.
        ConfigError::FileParse { cause, .. } => error(
            "settings file",
            cause.to_string().lines().next().unwrap_or("cannot be read"),
        ),
        ConfigError::NotFound(key) => error(key, "is missing"),
        ConfigError::Type { key, expected, .. } => error(
            key.unwrap_or_default(),
            if expected.contains("integer") {
                "must be an integer"
            } else if expected == "a boolean" {
                "must be true or false"
            } else {
                "has the wrong type"
            },
        ),
        ConfigError::At {
            error: cause, key, ..
        } => {
            let inner = describe(*cause);
            let mut path = key.unwrap_or_default();
            if !path.is_empty() && !inner.key.is_empty() {
                path.push('.');
            }
            path.push_str(&inner.key);
            error(path, inner.problem)
        }
        ConfigError::Message(text) => match text
            .strip_prefix("unknown field `")
            .and_then(|rest| rest.split_once("`, "))
        {
            Some((field, _)) => error(field, "is not a setting"),
            None => error("", "has a value that is not allowed"),
        },
        _ => error("settings", "cannot be read"),
    }
}

/// What the types cannot say: the smallest number allowed, and an address that is safe to use.
fn check(settings: &mut Settings) -> Vec<SettingsError> {
    let Settings {
        engine,
        limits,
        retention,
        database,
        imap,
        smtp,
        ai,
        ..
    } = settings;
    let mut errors: Vec<SettingsError> = [
        ("engine.max_mailboxes", engine.max_mailboxes == 0),
        ("engine.copies_per_mailbox", engine.copies_per_mailbox == 0),
        ("engine.memory_budget_mb", engine.memory_budget_mb == 0),
        (
            "limits.graph_requests_per_10_min",
            limits.graph_requests_per_10_min == 0,
        ),
        (
            "limits.graph_open_requests",
            limits.graph_open_requests == 0,
        ),
        (
            "limits.graph_upload_mb_per_5_min",
            limits.graph_upload_mb_per_5_min == 0,
        ),
        (
            "limits.gmail_imports_per_second",
            limits.gmail_imports_per_second == 0,
        ),
        ("limits.imap_connections", limits.imap_connections == 0),
        ("retention.log_days", retention.log_days == 0),
        ("retention.ledger_days", retention.ledger_days == 0),
        (
            "smtp.port",
            smtp.as_ref().is_some_and(|smtp| smtp.port == 0),
        ),
    ]
    .into_iter()
    .filter(|(_, zero)| *zero)
    .map(|(key, _)| error(key, "must be 1 or more"))
    .collect();

    // Two listeners keep one each. The heartbeat, the claim round and the work need one each.
    if database.max_connections < 5 {
        errors.push(error("database.max_connections", "must be 5 or more"));
    }
    // The address check looks at names only, so an address here would allow nothing.
    let name = |host: &String| matches!(url::Host::parse(host), Ok(url::Host::Domain(_)));
    if !imap.allowed_private_hosts.iter().all(name) {
        errors.push(error("imap.allowed_private_hosts", "must be a host name"));
    }
    if let Some(smtp) = smtp {
        match mail_server(&smtp.host) {
            Some(host) => smtp.host = host,
            None => errors.push(error(
                "smtp.host",
                "must be only a name or an IP address, such as smtp.example.com or 2001:db8::1; the port goes into smtp.port",
            )),
        }
    }
    if let Some(ai) = ai {
        errors.extend(model(ai));
    }
    match origin(&settings.public_url, settings.allow_insecure_http) {
        Ok(origin) => settings.public_url = origin,
        Err(problem) => errors.push(error("public_url", problem)),
    }
    if let Err(problem) = database_address(settings.database.url.expose_secret()) {
        errors.push(error("database.url", problem));
    }
    errors
}

/// Only an address, because the path of the question is put behind it, and the key goes into a header.
fn model(ai: &mut AiSettings) -> Vec<SettingsError> {
    let mut errors = Vec::new();
    ai.api_key = ai
        .api_key
        .take()
        .filter(|key| !key.expose_secret().is_empty());
    let key = ai.api_key.as_ref().map_or("", ExposeSecret::expose_secret);
    if !key.chars().all(|sign| sign.is_ascii_graphic()) {
        errors.push(error(
            "ai.api_key",
            "must hold only letters without accents, digits and signs, and no blank or line end",
        ));
    }
    if ai.model.trim().is_empty() {
        errors.push(error("ai.model", "is missing"));
    }
    let url = url::Url::parse(&ai.url).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && !url.authority().contains('@')
            && url.query().is_none()
            && url.fragment().is_none()
    });
    let Some(url) = url else {
        errors.push(error("ai.url", "must be only an address such as http://localhost:11434/v1; a key belongs in ai.api_key"));
        return errors;
    };
    let is_here = match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    if ai.api_key.is_some() && url.scheme() == "http" && !is_here {
        errors.push(error(
            "ai.api_key",
            "needs an address that begins with https://, or a model on this computer",
        ));
    }
    ai.url = url.into();
    errors
}

/// As it is looked up. The parser lets signs through that no name has.
fn mail_server(text: &str) -> Option<String> {
    if text.parse::<IpAddr>().is_ok() {
        return Some(text.to_owned());
    }
    let Ok(url::Host::Domain(name)) = url::Host::parse(text) else {
        return None;
    };
    let sign = |sign: char| sign.is_ascii_alphanumeric() || matches!(sign, '-' | '_');
    let good = name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label.chars().all(sign)
                && !label.starts_with('-')
                && !label.ends_with('-')
        });
    good.then_some(name)
}

/// A wrong address is named here, without its value, before `sqlx` sees it.
fn database_address(text: &str) -> Result<(), &'static str> {
    // The parser drops it with all that follows.
    if text.contains('#') {
        return Err(
            "must not hold a #; a password with special signs belongs in database.password",
        );
    }
    let url = url::Url::parse(text)
        .ok()
        .filter(|url| matches!(url.scheme(), "postgres" | "postgresql") && url.has_authority())
        .ok_or("must be an address such as postgres://user@host:5432/name")?;
    let known = |name: &str| {
        DATABASE_PARAMETERS.contains(&name) || name.starts_with("options[") && name.ends_with(']')
    };
    if url.query_pairs().all(|(name, _)| known(&name)) {
        Ok(())
    } else {
        Err(
            "has an unknown parameter after the question mark; the usual ones are sslmode, sslrootcert and options, and a password with special signs belongs in database.password",
        )
    }
}

/// The origin of the address. The parser repairs its input, and later code builds links and cookie
/// rules on the text, so this is what `load` hands on.
fn origin(text: &str, allow_insecure_http: bool) -> Result<String, &'static str> {
    const SCHEME: &str = "must begin with https:// or http://";
    let url = match url::Url::parse(text) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => url,
        Ok(_) => return Err(SCHEME),
        Err(_) => {
            let text = text.trim_start().to_ascii_lowercase();
            return Err(if text.starts_with("http:") || text.starts_with("https:") {
                "is not a valid address"
            } else {
                SCHEME
            });
        }
    };
    let origin = url.origin().ascii_serialization();
    // A user, a path, a query or a fragment each make the whole address longer than this.
    if url.as_str() != format!("{origin}/") {
        return Err("must be only the address of the server, such as https://mail.example.com");
    }
    let this_computer = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() == "http" && !allow_insecure_http && !this_computer {
        return Err("must begin with https://, or set allow_insecure_http to true");
    }
    // The parser lets signs through that no name can have.
    if emaigrator_server::csrf(&origin).is_err() {
        return Err("is not a valid address");
    }
    Ok(origin)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    #[test]
    fn a_value_that_is_not_text_is_an_error_without_the_value() {
        let broken = OsString::from_vec(b"hunter2\xff".to_vec());
        let vars = [("EMAIGRATOR_DATABASE__PASSWORD".into(), broken.clone())];
        let errors = text_env(vars.into_iter()).unwrap_err();
        assert_eq!(
            errors[0].to_string(),
            "EMAIGRATOR_DATABASE__PASSWORD: is not valid text"
        );
        let other = [("OTHER".into(), broken)];
        assert_eq!(text_env(other.into_iter()).unwrap().len(), 0);
    }
}
