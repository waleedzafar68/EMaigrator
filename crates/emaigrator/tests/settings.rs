#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use emaigrator::settings::load_from;
use emaigrator_core::{Settings, SmtpTls};
use secrecy::ExposeSecret;

const BASE: &str =
    "[database]\nurl = \"postgres://localhost/e\"\n[secrets]\nmaster_key = \"QUJD\"\n";
/// Stands for a password or a key that somebody put in the wrong place.
const SECRET: &str = "sup3rs3cret";
const NOT_AN_ORIGIN: &str =
    "public_url: must be only the address of the server, such as https://mail.example.com";

fn settings_file(text: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "settings-{}-{}.toml",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&path, text).unwrap();
    path
}

fn load(file: &str, env: &[(&str, &str)]) -> Result<Settings, Vec<String>> {
    let env = env
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
    let path = settings_file(file);
    let result = load_from(Some(&path), env);
    fs::remove_file(path).unwrap();
    result.map_err(|errors| errors.iter().map(ToString::to_string).collect())
}

fn loads(file: &str, env: &[(&str, &str)]) -> Settings {
    load(file, env).unwrap()
}

/// The errors of a start that fails. None of them may show the secret.
fn refused(file: &str, env: &[(&str, &str)]) -> Vec<String> {
    let errors = load(file, env).unwrap_err();
    for error in &errors {
        assert!(!error.contains("s3cret"), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
    }
    errors
}

#[test]
fn g46_an_unknown_key_stops_the_start() {
    assert_eq!(
        refused(&format!("max_mailboxes = 3\n{BASE}"), &[]),
        ["max_mailboxes: is not a setting"]
    );
    assert_eq!(
        refused(BASE, &[("EMAIGRATOR_ENGINE__MAX_MAILBOXS", "3")]),
        ["engine.max_mailboxs: is not a setting"]
    );
    assert_eq!(
        refused(BASE, &[("EMAIGRATOR_DATABASE_URL", "x")]),
        ["database_url: is not a setting"]
    );
    loads(
        BASE,
        &[
            ("EMAIGRATOR_CONFIG", "x"),
            ("EMAIGRATOR_SECRET_FROM", "x"),
            ("EMAIGRATOR_SECRET_TO", "x"),
            ("EMAIGRATOR_IMAGE", "x"),
            ("EMAIGRATOR_VERSION", "x"),
            ("PATH", "x"),
        ],
    );
}

/// Every `.rs` file under `folder`, without the files named `settings.rs` and without comments.
fn code(folder: &Path) -> String {
    let mut text = String::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            text += &code(&path);
        } else if path.extension().is_some_and(|end| end == "rs")
            && path.file_name().is_some_and(|name| name != "settings.rs")
        {
            for line in fs::read_to_string(path).unwrap().lines() {
                text += line.split("//").next().unwrap_or_default();
                text += "\n";
            }
        }
    }
    text
}

/// The fields of the settings types, without the sections, the keys of `[smtp]` and `public_url`.
fn setting_names(source: &str) -> Vec<&str> {
    let types = source.split("SettingsError").next().unwrap();
    types
        .split("pub struct ")
        .filter(|block| !block.starts_with("SmtpSettings"))
        .flat_map(|block| block.split("pub ").skip(1))
        .filter_map(|field| field.split_once(':'))
        .filter(|(name, rest)| {
            let kind = rest.split([',', '\n', '}']).next().unwrap_or_default();
            name.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                && !kind.trim().ends_with("Settings")
                && *name != "public_url"
        })
        .map(|(name, _)| name)
        .collect()
}

#[test]
fn g46_every_setting_has_a_reader_or_a_task() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let source = fs::read_to_string(crates.join("core/src/settings.rs")).unwrap();
    let names = setting_names(&source);
    assert_eq!(names.len(), 32, "{names:?}");
    let code: String = ["connectors", "engine", "server", "emaigrator"]
        .iter()
        .map(|name| code(&crates.join(name).join("src")))
        .collect();
    for name in names {
        let is_read = code.match_indices(&format!(".{name}")).any(|(at, found)| {
            !code[at + found.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
        });
        assert!(is_read, "nothing reads {name}");
    }
}

#[test]
fn a_database_address_with_an_unknown_part_is_refused() {
    let file = "[secrets]\nmaster_key = \"QUJD\"\n";
    let url = |value| [("EMAIGRATOR_DATABASE__URL", value)];
    for value in ["mysql://u@h/d", "nothing", "postgres:u@h/d"] {
        assert_eq!(
            refused(file, &url(value)),
            ["database.url: must be an address such as postgres://user@host:5432/name"],
            "{value}"
        );
    }
    for value in [
        "postgres://u@h/d?sslmod=require",
        "postgres://u@h/d?password=a&hunter2",
        "postgres://u@h/d?options[geqo=off",
    ] {
        assert_eq!(
            refused(file, &url(value)),
            [
                "database.url: has an unknown parameter after the question mark; the usual ones are sslmode, sslrootcert and options, and a password with special signs belongs in database.password"
            ],
            "{value}"
        );
    }
    for value in [
        "postgres://u:hunter2#x@h/d",
        "postgres://u@h/d?password=a#hunter2",
        "postgres://u@h/d#hunter2",
    ] {
        assert_eq!(
            refused(file, &url(value)),
            [
                "database.url: must not hold a #; a password with special signs belongs in database.password"
            ],
            "{value}"
        );
    }
    // Every name that `sqlx` knows.
    let known = "sslmode ssl-mode sslrootcert ssl-root-cert ssl-ca sslcert ssl-cert sslkey ssl-key \
                 statement-cache-capacity host hostaddr port dbname user password application_name \
                 options options[geqo]";
    let all: Vec<String> = known.split_whitespace().map(|n| format!("{n}=1")).collect();
    let all = format!("postgresql://u@h:5432/d?{}", all.join("&"));
    loads(file, &url(&all));
    loads(file, &url("postgres:///d?host=/tmp"));
}

#[test]
fn a_private_host_that_is_no_name_is_refused() {
    for value in [
        "10.0.0.5",
        "[::1]",
        "::1",
        "10.0.0.0/8",
        "a.lan,127.1",
        "a.lan:993",
    ] {
        assert_eq!(
            refused(BASE, &[("EMAIGRATOR_IMAP__ALLOWED_PRIVATE_HOSTS", value)]),
            ["imap.allowed_private_hosts: must be a host name"],
            "{value}"
        );
    }
}

#[test]
fn core_new_15_days_below_one_stop_the_start() {
    assert_eq!(
        refused(BASE, &[("EMAIGRATOR_RETENTION__LOG_DAYS", "-1")]),
        ["retention.log_days: must be an integer"]
    );
    assert_eq!(
        refused(
            &format!("{BASE}[retention]\nlog_days = 0\n"),
            &[("EMAIGRATOR_LIMITS__GRAPH_OPEN_REQUESTS", "0")]
        ),
        [
            "limits.graph_open_requests: must be 1 or more",
            "retention.log_days: must be 1 or more"
        ]
    );
    // Every number, and the address check in the same answer.
    let numbers = [
        "engine.max_mailboxes",
        "engine.copies_per_mailbox",
        "engine.memory_budget_mb",
        "limits.graph_requests_per_10_min",
        "limits.graph_open_requests",
        "limits.graph_upload_mb_per_5_min",
        "limits.gmail_imports_per_second",
        "limits.imap_connections",
        "retention.log_days",
        "retention.ledger_days",
    ];
    let mut env: Vec<(String, &str)> = numbers
        .iter()
        .map(|key| {
            let name = key.replace('.', "__").to_uppercase();
            (format!("EMAIGRATOR_{name}"), "0")
        })
        .collect();
    env.push(("EMAIGRATOR_DATABASE__MAX_CONNECTIONS".to_owned(), "4"));
    env.push(("EMAIGRATOR_PUBLIC_URL".to_owned(), "ftp://localhost"));
    let env: Vec<(&str, &str)> = env.iter().map(|(n, v)| (n.as_str(), *v)).collect();
    let mut expected: Vec<String> = numbers
        .iter()
        .map(|key| format!("{key}: must be 1 or more"))
        .collect();
    expected.push("database.max_connections: must be 5 or more".to_owned());
    expected.push("public_url: must begin with https:// or http://".to_owned());
    assert_eq!(refused(BASE, &env), expected);

    let five = [("EMAIGRATOR_DATABASE__MAX_CONNECTIONS", "5")];
    assert_eq!(loads(BASE, &five).database.max_connections, 5);
}

#[test]
fn wrk_new_20_a_setting_has_one_place() {
    assert_eq!(
        refused(&format!("{BASE}[orchestration]\nmax_mailboxes = 3\n"), &[]),
        ["orchestration: is not a setting"]
    );
    let file = format!("{BASE}[engine]\nmax_mailboxes = 3\n");
    assert_eq!(loads(&file, &[]).engine.max_mailboxes, 3);
    let env = [("EMAIGRATOR_ENGINE__MAX_MAILBOXES", "5")];
    assert_eq!(loads(&file, &env).engine.max_mailboxes, 5);

    let quoted = "\"engine.max_mailboxes\" = 3\n";
    for file in [format!("{quoted}{BASE}"), format!("{quoted}{file}")] {
        // Which of the two places won changed from one load to the next.
        for _ in 0..20 {
            assert_eq!(
                refused(&file, &[]),
                ["engine.max_mailboxes: is not a setting"]
            );
        }
    }
    assert_eq!(
        refused(&format!("\"trusted_proxies[0]\" = \"a\"\n{BASE}"), &[]),
        ["trusted_proxies[0]: is not a setting"]
    );
    for name in [
        "EMAIGRATOR_ENGINE.MAX_MAILBOXES",
        "EMAIGRATOR_IMAP__ALLOWED_PORTS[0]",
        "EMAIGRATOR_ENGINE__max_mailboxes",
        "EMAIGRATOR_",
        "EMAIGRATOR___LISTEN",
    ] {
        assert_eq!(
            refused(BASE, &[(name, "3")]),
            [format!("{name}: is not a setting")]
        );
    }
}

#[test]
fn ops_new_9_a_limit_for_one_account_is_refused_not_ignored() {
    assert_eq!(
        refused(&format!("{BASE}[limits]\n\"graph:contoso\" = 5\n"), &[]),
        ["limits.graph:contoso: is not a setting"]
    );
    assert_eq!(
        refused(BASE, &[("EMAIGRATOR_LIMITS__GRAPH:CONTOSO", SECRET)]),
        ["EMAIGRATOR_LIMITS__GRAPH:CONTOSO: is not a setting"]
    );
}

#[test]
fn plain_http_needs_this_computer_or_the_switch() {
    let url = |value| [("EMAIGRATOR_PUBLIC_URL", value)];
    for value in [
        "https://mail.example.com",
        "http://localhost:8080",
        "http://127.0.0.1:3000",
        "http://[::1]:8080",
    ] {
        loads(BASE, &url(value));
    }
    for value in [
        "http://mail.example.com",
        "http://192.168.1.10:8080",
        "http://localhost.example.com",
    ] {
        assert_eq!(
            refused(BASE, &url(value)),
            ["public_url: must begin with https://, or set allow_insecure_http to true"],
            "{value}"
        );
        loads(
            BASE,
            &[url(value)[0], ("EMAIGRATOR_ALLOW_INSECURE_HTTP", "true")],
        );
    }
    for value in [
        "mail.example.com",
        "localhost:8080",
        "ftp://localhost",
        "ftp://ex ample.com",
    ] {
        assert_eq!(
            refused(BASE, &url(value)),
            ["public_url: must begin with https:// or http://"],
            "{value}"
        );
    }
    for value in ["https://", "https://ex ample.com", "http://localhost:99999"] {
        assert_eq!(
            refused(BASE, &url(value)),
            ["public_url: is not a valid address"],
            "{value}"
        );
    }
}

#[test]
fn the_public_url_is_stored_as_an_origin() {
    for value in [
        "HTTPS://Mail.Example.com/",
        " HTTPS://Mail.Example.com/",
        "https://mail.example.com:443",
    ] {
        let settings = loads(BASE, &[("EMAIGRATOR_PUBLIC_URL", value)]);
        assert_eq!(settings.public_url, "https://mail.example.com", "{value}");
    }
    assert_eq!(loads(BASE, &[]).public_url, "http://localhost:8080");
    for value in [
        "https://mail.example.com/app",
        "https://mail.example.com?a",
        "https://mail.example.com#b",
        "https://user:hunter2@mail.example.com",
        "http://localhost@example.com",
    ] {
        for switch in ["false", "true"] {
            let env = [
                ("EMAIGRATOR_PUBLIC_URL", value),
                ("EMAIGRATOR_ALLOW_INSECURE_HTTP", switch),
            ];
            assert_eq!(refused(BASE, &env), [NOT_AN_ORIGIN], "{value} {switch}");
        }
    }
}

/// The server trusts this origin, and a browser sends the same text.
#[test]
fn every_public_url_that_loads_can_be_trusted() {
    for (value, origin) in [
        (
            "https://mail.example.com:8443",
            "https://mail.example.com:8443",
        ),
        ("http://NAS.Example.com:80", "http://nas.example.com"),
        ("http://nas_1:8080/", "http://nas_1:8080"),
        ("http://192.168.1.10:8080", "http://192.168.1.10:8080"),
        ("https://[2001:DB8::0:1]:8443", "https://[2001:db8::1]:8443"),
        ("http://[::1]", "http://[::1]"),
        ("https://Bücher.example", "https://xn--bcher-kva.example"),
        (
            "https://例え.テスト:444",
            "https://xn--r8jz45g.xn--zckzah:444",
        ),
    ] {
        let env = [
            ("EMAIGRATOR_PUBLIC_URL", value),
            ("EMAIGRATOR_ALLOW_INSECURE_HTTP", "true"),
        ];
        assert_eq!(loads(BASE, &env).public_url, origin);
        assert!(emaigrator_server::csrf(origin).is_ok(), "{origin}");
    }
    // Every other sign that the parser of the address lets through in a name.
    let mut loaded = 0;
    for sign in (' '..='~').filter(|sign| !sign.is_ascii_alphanumeric()) {
        let value = format!("https://a{sign}b.example.com");
        match load(BASE, &[("EMAIGRATOR_PUBLIC_URL", &value)]) {
            Ok(settings) => {
                loaded += 1;
                assert!(
                    emaigrator_server::csrf(&settings.public_url).is_ok(),
                    "{value}"
                );
            }
            Err(errors) => assert!(errors[0].starts_with("public_url: "), "{errors:?}"),
        }
    }
    assert!(loaded > 2);
    assert_eq!(
        refused(
            BASE,
            &[("EMAIGRATOR_PUBLIC_URL", "https://a\"b.example.com")]
        ),
        ["public_url: is not a valid address"]
    );
}

#[test]
fn the_address_and_the_name_of_a_model_belong_together() {
    let url = ("EMAIGRATOR_AI__URL", "http://localhost:11434/v1");
    let model = ("EMAIGRATOR_AI__MODEL", "granite4.2:3b");
    let ai = loads(BASE, &[url, model]).ai.unwrap();
    assert_eq!((ai.url.as_str(), ai.model.as_str()), (url.1, model.1));
    assert!(ai.api_key.is_none());
    assert_eq!(refused(BASE, &[url]), ["ai.model: is missing"]);
    assert_eq!(refused(BASE, &[model]), ["ai.url: is missing"]);
    // As the lines of the example stand there, without the comment sign.
    let file =
        |url, model| format!("{BASE}[ai]\nurl = {url:?}\nmodel = {model:?}\napi_key = \"\"\n");
    let ai = loads(&file(url.1, model.1), &[]).ai.unwrap();
    assert!(ai.api_key.is_none());
    for blank in ["", " "] {
        assert_eq!(refused(&file(url.1, blank), &[]), ["ai.model: is missing"]);
    }
    assert!(loads(BASE, &[]).ai.is_none());
}

#[test]
fn the_key_of_a_model_does_not_cross_the_network_in_plain_text() {
    let load = |url, key| {
        [
            ("EMAIGRATOR_AI__URL", url),
            ("EMAIGRATOR_AI__MODEL", "m"),
            ("EMAIGRATOR_AI__API_KEY", key),
        ]
    };
    for url in [
        "http://ai.example.com/v1",
        "http://192.168.1.10:11434/v1",
        "http://localhost.example.com/v1",
        "http://notlocalhost/v1",
        "http://[2001:db8::1]/v1",
    ] {
        assert_eq!(
            refused(BASE, &load(url, SECRET)),
            ["ai.api_key: needs an address that begins with https://, or a model on this computer"],
            "{url}"
        );
        loads(BASE, &load(url, ""));
    }
    for url in [
        "https://ai.example.com/v1",
        "http://localhost:11434/v1",
        "http://127.0.0.2:11434/v1",
        "http://[::1]:11434/v1",
    ] {
        let ai = loads(BASE, &load(url, SECRET)).ai.unwrap();
        assert!(!format!("{ai:?}").contains(SECRET));
        assert_eq!(ai.api_key.unwrap().expose_secret(), SECRET, "{url}");
    }
    // It goes into a header.
    for key in ["hunter2\n", "hunter 2", "hünter2", "hunter2\u{200b}"] {
        assert_eq!(
            refused(BASE, &load("https://ai.example.com/v1", key)),
            [
                "ai.api_key: must hold only letters without accents, digits and signs, and no blank or line end"
            ]
        );
    }
    for url in [
        "localhost:11434/v1",
        "ftp://localhost/v1",
        "nothing",
        "http://user:hunter2@localhost/v1",
        "http://hunter2@localhost/v1",
        "http://localhost/v1?key=hunter2",
        "http://localhost/v1#hunter2",
    ] {
        assert_eq!(
            refused(BASE, &load(url, "")),
            [
                "ai.url: must be only an address such as http://localhost:11434/v1; a key belongs in ai.api_key"
            ],
            "{url}"
        );
    }
}

const MAIL: &str = "[smtp]\nport = 587\nfrom = \"a@example.com\"\n";

#[test]
fn a_mail_server_without_tls_must_be_asked_for() {
    let smtp = loads(&format!("{BASE}{MAIL}host = \"smtp.example.com\"\n"), &[]).smtp;
    assert_eq!(smtp.unwrap().tls, SmtpTls::StartTls);
}

#[test]
fn a_mail_server_name_that_cannot_work_stops_the_start() {
    const HOST: &str = "EMAIGRATOR_SMTP__HOST";
    let long = "a".repeat(64);
    let bad = [
        "  ",
        "mail hunter2.example.com",
        "smtp://hunter2.example.com",
        "hunter2.example.com:587",
        "hunter2.example.com/",
        "hunter2@example.com",
        "hunter2.example.com\n",
        "hunter2\"b.example.com",
        "hunter2..example.com",
        "-hunter2.example.com",
        ".",
        "[::1]",
        "1.2.3.4.5",
        &long,
    ];
    let problem = "smtp.host: must be only a name or an IP address, such as smtp.example.com or 2001:db8::1; the port goes into smtp.port";
    for host in bad {
        let by_env = refused(&format!("{BASE}{MAIL}"), &[(HOST, host)]);
        assert_eq!(by_env, [problem], "{host:?}");
        // The escapes of Rust and TOML are the same for what stands here.
        let by_file = refused(&format!("{BASE}{MAIL}host = {host:?}\n"), &[]);
        assert_eq!(by_file, [problem], "{host:?}");
    }
    let empty = refused(&format!("{BASE}{MAIL}host = \"\"\n"), &[]);
    assert_eq!(empty, [problem]);
    for (host, stored) in [
        ("smtp.example.com", "smtp.example.com"),
        ("SMTP", "smtp"),
        ("mail_relay-1.lan", "mail_relay-1.lan"),
        ("bücher.example", "xn--bcher-kva.example"),
        ("192.0.2.1", "192.0.2.1"),
        ("2001:db8::1", "2001:db8::1"),
    ] {
        let smtp = loads(&format!("{BASE}{MAIL}"), &[(HOST, host)]).smtp;
        assert_eq!(smtp.unwrap().host, stored);
    }

    let good = format!("{BASE}{MAIL}host = \"smtp.example.com\"\n");
    let by_env = refused(&good, &[("EMAIGRATOR_SMTP__PORT", "0")]);
    let by_file = refused(&good.replace("587", "0"), &[]);
    for problems in [by_env, by_file] {
        assert_eq!(problems, ["smtp.port: must be 1 or more"]);
    }
}

#[test]
fn texts_and_lists_arrive_as_written() {
    for password in ["00123", "true", "1e5", "p@ss:w/rd#,x"] {
        let settings = loads(BASE, &[("EMAIGRATOR_DATABASE__PASSWORD", password)]);
        assert_eq!(
            settings.database.password.unwrap().expose_secret(),
            password
        );
    }
    let settings = loads(
        BASE,
        &[
            ("EMAIGRATOR_IMAP__ALLOWED_PORTS", "1143"),
            ("EMAIGRATOR_IMAP__ALLOWED_PRIVATE_HOSTS", "a.lan, b.lan"),
            ("EMAIGRATOR_TRUSTED_PROXIES", "10.0.0.0/8"),
            ("EMAIGRATOR_SECRETS__PREVIOUS_KEYS", "QUJD,REVG"),
            ("EMAIGRATOR_SECRETS__MASTER_KEY", ""),
        ],
    );
    assert_eq!(settings.imap.allowed_ports, [1143]);
    assert_eq!(settings.imap.allowed_private_hosts, ["a.lan", "b.lan"]);
    assert_eq!(settings.trusted_proxies, ["10.0.0.0/8"]);
    let previous: Vec<&str> = settings
        .secrets
        .previous_keys
        .iter()
        .map(ExposeSecret::expose_secret)
        .collect();
    assert_eq!(previous, ["QUJD", "REVG"]);
    assert_eq!(settings.secrets.master_key.unwrap().expose_secret(), "QUJD");
}

#[test]
fn an_error_names_the_key_and_hides_the_value() {
    for (name, expected) in [
        (
            "ENGINE__MAX_MAILBOXES",
            "engine.max_mailboxes: must be an integer",
        ),
        (
            "ALLOW_INSECURE_HTTP",
            "allow_insecure_http: must be true or false",
        ),
        (
            "SECRETS__MODE",
            "secrets.mode: has a value that is not allowed",
        ),
        (
            "GRAPH__IMPORT_MODE",
            "graph.import_mode: has a value that is not allowed",
        ),
        ("LISTEN", "listen: has a value that is not allowed"),
        ("DATABASE", "database: has a value that is not allowed"),
        (
            "IMAP__ALLOWED_PORTS",
            "imap.allowed_ports[0]: must be an integer",
        ),
        ("SECRETS__MASTERKEY", "secrets.masterkey: is not a setting"),
    ] {
        let name = format!("EMAIGRATOR_{name}");
        assert_eq!(refused(BASE, &[(&name, SECRET)]), [expected]);
    }
    assert_eq!(
        refused(BASE, &[("EMAIGRATOR_SECRETS__MODE", "AwsKms")]),
        ["secrets.mode: has a value that is not allowed"]
    );
    assert_eq!(
        refused(BASE, &[("EMAIGRATOR_IMAP__ALLOWED_PORTS", "99999")]),
        ["imap.allowed_ports[0]: must be an integer"]
    );
    for (line, expected) in [
        (
            format!("previous_keys = \"{SECRET}\""),
            "secrets.previous_keys: has a value that is not allowed",
        ),
        (
            format!("previous_keys = [[\"{SECRET}\"]]"),
            "secrets.previous_keys[0]: has the wrong type",
        ),
        (
            format!("key_url = {{ a = \"{SECRET}\" }}"),
            "secrets.key_url: has the wrong type",
        ),
        (
            format!("pasword = \"{SECRET}\""),
            "secrets.pasword: is not a setting",
        ),
    ] {
        assert_eq!(refused(&format!("{BASE}{line}\n"), &[]), [expected]);
    }
    for (url, expected) in [
        (
            format!("http://user:{SECRET}@mail.example.com"),
            NOT_AN_ORIGIN,
        ),
        (
            format!("ftp://{SECRET}"),
            "public_url: must begin with https:// or http://",
        ),
    ] {
        assert_eq!(
            refused(BASE, &[("EMAIGRATOR_PUBLIC_URL", &url)]),
            [expected]
        );
    }
    assert_eq!(
        refused("[secrets]\nmaster_key = \"sup3rs3cret\"\n", &[]),
        ["database: is missing"]
    );
    assert_eq!(
        refused(&format!("[database]\npassword = \"{SECRET}\"\n"), &[]),
        ["database.url: is missing"]
    );
    assert_eq!(
        refused("[database\nurl = \"hunter2\"\n", &[]),
        ["settings file: TOML parse error at line 1, column 10"]
    );
    let unquoted = refused(&format!("master_key = {SECRET}\n"), &[]);
    assert!(unquoted[0].starts_with("settings file: TOML parse error at line 1, column "));
    // Which file, and why: a path with a typing error and a file without rights need different work.
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    for (file, reason) in [
        (folder.join("no-such-settings"), "entity not found"),
        (folder.to_owned(), "is a directory"),
    ] {
        let errors = load_from(Some(&file), []).unwrap_err();
        let expected = format!("settings file: {} cannot be read: {reason}", file.display());
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].to_string(), expected);
    }
}
