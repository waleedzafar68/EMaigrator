#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::{Db, Log, TEST_KEY, db, db_on, keys, secret_settings, tenant};
use emaigrator_connectors::{ConnectionSpec, ImapTls};
use emaigrator_core::{
    Access, Account, AuthMethod, JobStatus, ProviderId, SecretMode, SecretSettings, Side, TenantId,
};
use emaigrator_engine::{
    MissingSecret, SecretError, StoreError, key_wrapper, open, seal,
    secrets::{credential_for, keeps_secret, put_credential, seal_new},
};
use secrecy::{ExposeSecret, SecretString};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

/// The base64 of 32 bytes `42`.
const OTHER_KEY: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";
const TENANT: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const CREDENTIAL: Uuid = Uuid::from_u128(0x4444_4444_4444_4444_8444_4444_4444_4444);
/// `hunter2` under `TEST_KEY`, for `TENANT` and `CREDENTIAL`.
const VECTOR: &str = "\
    011036333064636432393636633433333636003c111111111111111111111111\
    a041b69c9c25098940560f296d083e95d32eb2962104a65e15e2a13d145efd6d\
    cf6e7ec471b68ec02da7f97a9a069220222222222222222222222222f430d217\
    04e51e59530be7494e8349376209bffac1204f";

fn vector() -> Vec<u8> {
    (0..VECTOR.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&VECTOR[at..at + 2], 16).unwrap())
        .collect()
}

/// The error that stops the start.
async fn refused_as_error(settings: SecretSettings) -> SecretError {
    let Err(error) = key_wrapper(&settings).await else {
        panic!("the start is not stopped");
    };
    error
}

async fn refused(settings: SecretSettings) -> String {
    let SecretError::Config(text) = refused_as_error(settings).await else {
        panic!("no Config error");
    };
    text
}

#[tokio::test]
async fn g49_bad_master_key_stops_the_start() {
    // 33 bytes `00`.
    let too_long = "A".repeat(44);
    for value in ["", "AAEC", "not base64!", &too_long] {
        let text = refused(secret_settings(Some(value), &[])).await;
        assert!(text.contains("secrets.master_key"), "{text}");
        assert!(value.is_empty() || !text.contains(value), "{text}");

        let text = refused(secret_settings(Some(TEST_KEY), &[OTHER_KEY, value])).await;
        assert!(text.contains("secrets.previous_keys"), "{text}");
        assert!(value.is_empty() || !text.contains(value), "{text}");
        assert!(!text.contains(TEST_KEY), "{text}");
    }
    let mut vault = secret_settings(Some(TEST_KEY), &[]);
    vault.mode = SecretMode::AzureKeyVault;
    let text = refused(vault).await;
    if cfg!(feature = "key-vault") {
        assert!(text.contains("secrets.key_url"), "{text}");
    } else {
        assert!(text.contains("secrets.mode"), "{text}");
        assert!(text.contains("built without AzureKeyVault"), "{text}");
    }
}

#[test]
fn g135_unknown_secret_mode_is_an_error() {
    for mode in ["AwsKms", "typo"] {
        let error = toml::from_str::<SecretSettings>(&format!("mode = \"{mode}\"")).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("LocalKey"), "{text}");
        assert!(text.contains("AzureKeyVault"), "{text}");
    }
    let settings: SecretSettings = toml::from_str("mode = \"azurekeyvault\"").unwrap();
    assert_eq!(settings.mode, SecretMode::AzureKeyVault);
}

#[tokio::test]
async fn core_new_5_no_default_master_key() {
    let text = refused(secret_settings(None, &[])).await;
    assert!(text.contains("secrets.master_key"), "{text}");

    let public = format!("{}=", "A".repeat(43));
    let text = refused(secret_settings(Some(&public), &[])).await;
    assert!(text.contains("secrets.master_key"), "{text}");
    assert!(text.contains("public example key"), "{text}");
    let text = refused(secret_settings(Some(TEST_KEY), &[&public])).await;
    assert!(text.contains("public example key"), "{text}");
}

#[tokio::test]
async fn core_new_13_envelope_is_bound_to_tenant_and_credential() {
    let keys_a = keys(TEST_KEY, &[]).await;
    let tenant = TenantId::new(TENANT).unwrap();
    let vector = vector();
    assert_eq!(vector.len(), 115);
    let text = open(&*keys_a, tenant, CREDENTIAL, &vector).await.unwrap();
    assert_eq!(text.expose_secret(), "hunter2");

    let broken = async |tenant, credential, sealed: &[u8]| {
        matches!(
            open(&*keys_a, tenant, credential, sealed).await,
            Err(SecretError::Broken)
        )
    };
    let other = TenantId::new(Uuid::now_v7()).unwrap();
    assert!(broken(other, CREDENTIAL, &vector).await);
    assert!(broken(tenant, Uuid::now_v7(), &vector).await);
    let mut changed = vector.clone();
    changed[0] = 2;
    assert!(broken(tenant, CREDENTIAL, &changed).await);
    let other_key = async |sealed: &[u8]| {
        let opened = open(&*keys_a, tenant, CREDENTIAL, sealed).await;
        matches!(opened, Err(SecretError::Config(text)) if text.starts_with("secrets.master_key: "))
    };
    let is_name = |id: &[u8]| id.iter().all(|byte| b"0123456789abcdef".contains(byte));
    let mut names = 0;
    // The first bit makes another digit of a digit, the second one none.
    for (at, bit) in (0..vector.len()).flat_map(|at| [(at, 1), (at, 0x20)]) {
        let mut changed = vector.clone();
        changed[at] ^= bit;
        // The name of a key that this program does not have: it cannot know that the byte was changed.
        if (2..18).contains(&at) && is_name(&changed[2..18]) {
            names += 1;
            assert!(other_key(&changed).await, "byte {at}, {bit}");
        } else {
            assert!(
                broken(tenant, CREDENTIAL, &changed).await,
                "byte {at}, {bit}"
            );
        }
    }
    assert!((1..32).contains(&names), "{names}");

    // A fresh data key and fresh nonces for every seal.
    let secret = SecretString::from("hunter2");
    let one = seal(&*keys_a, tenant, CREDENTIAL, &secret).await.unwrap();
    let two = seal(&*keys_a, tenant, CREDENTIAL, &secret).await.unwrap();
    assert_eq!(one.len(), 115);
    // Wrap nonce, wrapped data key, payload nonce, payload.
    for part in [20..32, 32..80, 80..92, 92..115] {
        assert_ne!(one[part.clone()], two[part.clone()], "{part:?}");
    }

    // The key changes from A to B.
    let rotated = keys(OTHER_KEY, &[TEST_KEY]).await;
    let text = open(&*rotated, tenant, CREDENTIAL, &one).await.unwrap();
    assert_eq!(text.expose_secret(), "hunter2");
    let new = seal(&*rotated, tenant, CREDENTIAL, &secret).await.unwrap();
    let keys_b = keys(OTHER_KEY, &[]).await;
    assert!(open(&*keys_b, tenant, CREDENTIAL, &new).await.is_ok());
    assert!(other_key(&new).await);
}

#[tokio::test]
async fn core_new_14_empty_or_broken_envelope_is_a_typed_error() {
    let keys = keys(TEST_KEY, &[]).await;
    let tenant = TenantId::new(TENANT).unwrap();
    let vector = vector();
    for length in 0..vector.len() {
        let opened = open(&*keys, tenant, CREDENTIAL, &vector[..length]).await;
        assert!(matches!(opened, Err(SecretError::Broken)), "{length}");
    }
}

fn account(text: &str) -> Account {
    Account::parse(text).unwrap()
}

fn imap(account_name: &str) -> ConnectionSpec {
    ConnectionSpec::Imap {
        host: "mail.example.com".into(),
        port: 993,
        tls: ImapTls::Implicit,
        account: Some(account(account_name)),
    }
}

fn graph() -> ConnectionSpec {
    ConnectionSpec::Graph {
        tenant_id: "t".into(),
        client_id: "c".into(),
        account: None,
    }
}

/// A job with the pairs `a` to `x` and `b` to `y`.
struct Pairs {
    db: Db,
    job: Uuid,
    a: (Uuid, Account),
    b: (Uuid, Account),
}

async fn pairs() -> Pairs {
    pairs_on(db().await, ["a", "b"]).await
}

/// `pairs()` with other local parts at the source, in another database.
async fn pairs_on(db: Db, sources: [&str; 2]) -> Pairs {
    let job = db.store.create_job(db.tenant, None).await.unwrap().id;
    let mut made = Vec::new();
    for (position, source, dest) in [(1, sources[0], "x"), (2, sources[1], "y")] {
        let id = Uuid::now_v7();
        let source = account(&format!("{source}@old.example.com"));
        sqlx::query(
            "insert into mailboxes (id, job_id, position, source_account, dest_account)
             values ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(job)
        .bind(position)
        .bind(source.as_str())
        .bind(format!("{dest}@new.example.com"))
        .execute(&db.pool)
        .await
        .unwrap();
        made.push((id, source));
    }
    let b = made.pop().unwrap();
    let a = made.pop().unwrap();
    Pairs { db, job, a, b }
}

impl Pairs {
    async fn connection(&self, side: &str, provider: &str, auth: &str, settings: &str) {
        sqlx::query(
            "insert into connections (job_id, side, provider, auth, settings)
             values ($1, $2, $3, $4, $5::jsonb)
             on conflict (job_id, side) do update
             set provider = excluded.provider, auth = excluded.auth, settings = excluded.settings",
        )
        .bind(self.job)
        .bind(side)
        .bind(provider)
        .bind(auth)
        .bind(settings)
        .execute(&self.db.pool)
        .await
        .unwrap();
    }

    async fn put(&self, side: Side, mailbox: Option<Uuid>, secret: &str) {
        let keys = keys(TEST_KEY, &[]).await;
        let mut conn = self.db.pool.acquire().await.unwrap();
        let sealed = seal_new(&*keys, self.db.tenant, &secret.into()).await;
        put_credential(&mut conn, self.job, side, mailbox, sealed.unwrap())
            .await
            .unwrap();
    }

    /// The secret that opens a mailbox, or `None` when the engine has none for it.
    async fn opens(
        &self,
        side: Side,
        connection: (&ConnectionSpec, AuthMethod),
        mailbox: Option<(Uuid, &Account)>,
    ) -> Option<String> {
        let found = credential_for(
            &self.db.store,
            self.db.tenant,
            self.job,
            side,
            connection,
            mailbox,
        )
        .await;
        match found {
            Ok((_, secret)) => Some(secret.expose_secret().to_owned()),
            Err(StoreError::Secret(SecretError::Broken)) => None,
            Err(error) => panic!("{error:?}"),
        }
    }

    async fn rows(&self) -> i64 {
        sqlx::query_scalar("select count(*) from credentials")
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn g134_saving_twice_keeps_one_secret() {
    let pairs = pairs().await;
    pairs.connection("from", "imap", "ImapBasic", SOURCE).await;
    let spec = imap("A@OLD.example.com");
    let connection = (&spec, AuthMethod::ImapBasic);
    let mailbox = Some((pairs.a.0, &pairs.a.1));

    pairs.put(Side::From, None, "first").await;
    pairs.put(Side::From, None, "second").await;
    assert_eq!(pairs.rows().await, 1);
    let opened = pairs.opens(Side::From, connection, None).await;
    assert_eq!(opened.as_deref(), Some("second"));

    pairs.put(Side::From, Some(pairs.a.0), "own").await;
    pairs.put(Side::From, Some(pairs.a.0), "own again").await;
    assert_eq!(pairs.rows().await, 2);
    let opened = pairs.opens(Side::From, connection, None).await;
    assert_eq!(opened.as_deref(), Some("second"));
    let opened = pairs.opens(Side::From, connection, mailbox).await;
    assert_eq!(opened.as_deref(), Some("own again"));
}

#[test]
fn a_blank_secret_is_kept_only_for_the_same_account() {
    let server = |host: &str, port, tls, name: &str| ConnectionSpec::Imap {
        host: host.into(),
        port,
        tls,
        account: Some(account(name)),
    };
    let old = imap("a@old.example.com");
    let kept =
        |new: &ConnectionSpec, auth| keeps_secret((&old, AuthMethod::ImapBasic), (new, auth));
    let same = |new: &ConnectionSpec| kept(new, AuthMethod::ImapBasic);
    let (host, name) = ("mail.example.com", "a@old.example.com");

    assert!(same(&old));
    assert!(same(&server(host, 143, ImapTls::Implicit, name)));
    assert!(same(&server(host, 993, ImapTls::StartTls, name)));
    assert!(same(&server(
        "Mail.Example.com",
        993,
        ImapTls::Implicit,
        "A@OLD.example.com"
    )));
    assert!(!same(&server(
        "mail.example.org",
        993,
        ImapTls::Implicit,
        name
    )));
    assert!(!same(&server(
        host,
        993,
        ImapTls::Implicit,
        "b@old.example.com"
    )));
    // Only A to Z is folded.
    assert!(!keeps_secret(
        (&imap("Ä@old.example.com"), AuthMethod::ImapBasic),
        (&imap("ä@old.example.com"), AuthMethod::ImapBasic),
    ));
    assert!(!kept(&old, AuthMethod::WorkMailImpersonation));
    assert!(!same(&graph()));

    let app = |tenant_id: &str, client_id: &str| ConnectionSpec::Graph {
        tenant_id: tenant_id.into(),
        client_id: client_id.into(),
        account: None,
    };
    let kept = |old: &ConnectionSpec, new: &ConnectionSpec| {
        let auth = AuthMethod::GraphAppOAuth;
        keeps_secret((old, auth), (new, auth))
    };
    assert!(kept(&graph(), &app("t", "c")));
    assert!(!kept(&graph(), &app("u", "c")));
    assert!(!kept(&graph(), &app("t", "d")));

    let work_mail = |region: &str| ConnectionSpec::WorkMail {
        region: region.into(),
        account: None,
    };
    assert!(kept(&work_mail("eu-west-1"), &work_mail("eu-west-1")));
    assert!(!kept(&work_mail("eu-west-1"), &work_mail("us-east-1")));
}

#[tokio::test]
async fn a_password_opens_only_its_own_mailbox() {
    let pairs = pairs().await;
    let stored = SOURCE.replace("A@OLD", "a@old");
    pairs.connection("from", "imap", "ImapBasic", &stored).await;
    pairs.connection("to", "graph", "GraphAppOAuth", APP).await;
    let spec = imap("a@old.example.com");
    let connection = (&spec, AuthMethod::ImapBasic);
    pairs.put(Side::From, None, "pw-a").await;

    let opened = pairs.opens(Side::From, connection, None).await;
    assert_eq!(opened.as_deref(), Some("pw-a"));
    let upper = account("A@OLD.example.com");
    let opened = pairs
        .opens(Side::From, connection, Some((pairs.a.0, &upper)))
        .await;
    assert_eq!(opened.as_deref(), Some("pw-a"));
    let other = Some((pairs.b.0, &pairs.b.1));
    assert_eq!(pairs.opens(Side::From, connection, other).await, None);

    pairs.put(Side::From, Some(pairs.b.0), "pw-b").await;
    let opened = pairs.opens(Side::From, connection, other).await;
    assert_eq!(opened.as_deref(), Some("pw-b"));

    let app = graph();
    pairs.put(Side::To, None, "app-secret").await;
    for (id, name) in [&pairs.a, &pairs.b] {
        let connection = (&app, AuthMethod::GraphAppOAuth);
        let opened = pairs.opens(Side::To, connection, Some((*id, name))).await;
        assert_eq!(opened.as_deref(), Some("app-secret"));
    }
}

const SOURCE: &str = r#"{"kind":"imap","host":"mail.example.com","port":993,"tls":"implicit","account":"A@OLD.example.com"}"#;
const APP: &str = r#"{"kind":"graph","tenant_id":"t","client_id":"c","account":null}"#;

fn missing(side: Side, auth: AuthMethod, mailbox: Option<&str>) -> MissingSecret {
    MissingSecret {
        side,
        provider: match auth {
            AuthMethod::GraphAppOAuth => ProviderId::Graph,
            _ => ProviderId::Imap,
        },
        auth,
        mailbox: mailbox.map(account),
    }
}

#[tokio::test]
async fn missing_secrets_names_what_a_run_still_needs() {
    let pairs = pairs().await;
    let (store, me, job) = (&pairs.db.store, pairs.db.me, pairs.job);
    pairs.connection("from", "imap", "ImapBasic", SOURCE).await;
    pairs.connection("to", "graph", "GraphAppOAuth", APP).await;
    assert_eq!(
        store.missing_secrets(me, job).await.unwrap(),
        [
            missing(Side::From, AuthMethod::ImapBasic, None),
            missing(Side::From, AuthMethod::ImapBasic, Some("b@old.example.com")),
            missing(Side::To, AuthMethod::GraphAppOAuth, None),
        ]
    );

    pairs.put(Side::From, None, "pw-a").await;
    pairs.put(Side::To, None, "app-secret").await;
    assert_eq!(
        store.missing_secrets(me, job).await.unwrap(),
        [missing(
            Side::From,
            AuthMethod::ImapBasic,
            Some("b@old.example.com")
        )]
    );
    pairs.put(Side::From, Some(pairs.b.0), "pw-b").await;
    assert_eq!(store.missing_secrets(me, job).await.unwrap(), []);

    let source = imap("A@OLD.example.com");
    let app = graph();
    for ((id, name), own) in [(&pairs.a, "pw-a"), (&pairs.b, "pw-b")] {
        let mailbox = Some((*id, name));
        let connection = (&source, AuthMethod::ImapBasic);
        let opened = pairs.opens(Side::From, connection, mailbox).await;
        assert_eq!(opened.as_deref(), Some(own));
        let connection = (&app, AuthMethod::GraphAppOAuth);
        let opened = pairs.opens(Side::To, connection, mailbox).await;
        assert_eq!(opened.as_deref(), Some("app-secret"));
    }

    let destination = SOURCE.replace("A@OLD.example.com", "x@new.example.com");
    pairs
        .connection("to", "imap", "ImapBasic", &destination)
        .await;
    assert_eq!(
        store.missing_secrets(me, job).await.unwrap(),
        [missing(
            Side::To,
            AuthMethod::ImapBasic,
            Some("y@new.example.com")
        )]
    );

    let other = Access::Tenant(tenant(&pairs.db.pool).await);
    assert!(matches!(
        store.missing_secrets(other, job).await,
        Err(StoreError::NotFound)
    ));
}

#[tokio::test]
async fn renew_secret_gives_a_finished_job_its_secrets_back() {
    let pairs = pairs().await;
    let (store, me, job) = (&pairs.db.store, pairs.db.me, pairs.job);
    pairs.connection("from", "imap", "ImapBasic", SOURCE).await;
    pairs.connection("to", "graph", "GraphAppOAuth", APP).await;
    let set = async |sql: &'static str| {
        sqlx::query(sql)
            .bind(job)
            .execute(&pairs.db.pool)
            .await
            .unwrap();
    };
    let renew = async |access, side, mailbox: Option<&str>, secret: &str| {
        let mailbox = mailbox.map(account);
        let secret = SecretString::from(secret);
        store
            .renew_secret(access, job, side, mailbox.as_ref(), secret)
            .await
    };

    set("update jobs set status = 'Running', run_no = 1 where id = $1").await;
    assert!(matches!(
        renew(me, Side::From, None, "pw-a").await,
        Err(StoreError::InvalidState(JobStatus::Running))
    ));
    assert_eq!(pairs.rows().await, 0);

    set("update jobs set status = 'Completed' where id = $1").await;
    let source = imap("A@OLD.example.com");
    let app = graph();
    let b = Some((pairs.b.0, &pairs.b.1));
    for [own, app_secret, other] in [["pw-a", "app", "pw-b"], ["new-a", "new-app", "new-b"]] {
        renew(me, Side::From, None, own).await.unwrap();
        renew(me, Side::To, None, app_secret).await.unwrap();
        renew(me, Side::From, Some("B@OLD.example.com"), other)
            .await
            .unwrap();
        assert_eq!(pairs.rows().await, 3);
        assert_eq!(store.missing_secrets(me, job).await.unwrap(), []);
        let connection = (&source, AuthMethod::ImapBasic);
        let opened = pairs.opens(Side::From, connection, None).await;
        assert_eq!(opened.as_deref(), Some(own));
        let opened = pairs.opens(Side::From, connection, b).await;
        assert_eq!(opened.as_deref(), Some(other));
        let connection = (&app, AuthMethod::GraphAppOAuth);
        let opened = pairs.opens(Side::To, connection, b).await;
        assert_eq!(opened.as_deref(), Some(app_secret));
    }

    // One of several is wrong: the good one before it is not stored either.
    let mut refused = Vec::new();
    for (side, wrong) in [
        (Side::From, "nobody@old.example.com"),
        (Side::To, "b@old.example.com"),
    ] {
        let secrets = vec![
            (Side::From, None, "late".into()),
            (side, Some(account(wrong)), "late".into()),
        ];
        refused.push(store.renew_secrets(me, job, secrets).await);
    }
    assert!(
        refused
            .iter()
            .all(|all| matches!(all, Err(StoreError::NotFound)))
    );
    let opened = pairs.opens(Side::From, (&source, AuthMethod::ImapBasic), None);
    assert_eq!(opened.await.as_deref(), Some("new-a"));
    let read = store.job(me, job).await.unwrap();
    assert_eq!((read.status, read.run_no), (JobStatus::Completed, 1));

    for (side, mailbox) in [
        (Side::From, "c@old.example.com"),
        (Side::To, "b@old.example.com"),
        (Side::To, "y@new.example.com"),
    ] {
        assert!(
            matches!(
                renew(me, side, Some(mailbox), "no").await,
                Err(StoreError::NotFound)
            ),
            "{side:?} {mailbox}"
        );
    }
    let other = Access::Tenant(tenant(&pairs.db.pool).await);
    assert!(matches!(
        renew(other, Side::From, None, "no").await,
        Err(StoreError::NotFound)
    ));
    set("update jobs set data_deleted_at = now() where id = $1").await;
    assert!(matches!(
        renew(me, Side::From, None, "no").await,
        Err(StoreError::NotReady("DATA_DELETED"))
    ));
    assert_eq!(pairs.rows().await, 3);
}

/// A database whose own `lower()` turns `İ` into `i`.
async fn turkish() -> PgPool {
    let pool = db().await.pool;
    // The name keeps the time, so `database()` drops it later like any other.
    let name: String = sqlx::query_scalar("select current_database()::text || '_icu'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let create = format!(
        "create database {name} template template0 locale_provider icu icu_locale 'tr' locale 'C'"
    );
    sqlx::query(AssertSqlSafe(create))
        .execute(&pool)
        .await
        .unwrap();
    PgPool::connect_with(pool.connect_options().as_ref().clone().database(&name))
        .await
        .unwrap()
}

#[tokio::test]
async fn only_a_to_z_is_folded_in_any_database() {
    for db in [db().await, db_on(turkish().await).await] {
        let pairs = pairs_on(db, ["i", "b"]).await;
        let settings = SOURCE.replace("A@OLD", "İ@old");
        pairs
            .connection("from", "imap", "ImapBasic", &settings)
            .await;
        pairs.put(Side::From, None, "pw-dotted").await;

        let missing_now = pairs.db.store.missing_secrets(pairs.db.me, pairs.job);
        let named = missing(Side::From, AuthMethod::ImapBasic, Some("i@old.example.com"));
        assert!(missing_now.await.unwrap().contains(&named));
        let spec = imap("İ@old.example.com");
        let mailbox = Some((pairs.a.0, &pairs.a.1));
        let opened = pairs.opens(Side::From, (&spec, AuthMethod::ImapBasic), mailbox);
        assert_eq!(opened.await, None);

        // The unique index, the email checks and the lanes follow the same rule.
        let Db { pool, tenant, .. } = &pairs.db;
        let add = async |source: &str| {
            sqlx::query(
                "insert into mailboxes (id, job_id, position, source_account, dest_account)
                 values (gen_random_uuid(), $1, 3, $2, 'İ@new.example.com')",
            )
            .bind(pairs.job)
            .bind(source)
            .execute(pool)
            .await
        };
        add("İ@old.example.com").await.unwrap();
        let taken = add("I@old.example.com").await.unwrap_err();
        let taken = taken.as_database_error().unwrap();
        assert!(taken.is_unique_violation(), "{taken}");
        sqlx::query(
            "insert into users (id, tenant_id, email, password_hash)
             values (gen_random_uuid(), $1, 'İ@old.example.com', 'x')",
        )
        .bind(tenant.get())
        .execute(pool)
        .await
        .unwrap();

        sqlx::raw_sql(
            "update jobs set to_provider = 'graph';
             update mailboxes set dest_account = 'I@new.example.com' where position = 1;
             update mailboxes set dest_account = 'i@new.example.com' where position = 2",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(include_str!("../src/sql/enqueue_run.sql"))
            .bind(pairs.job)
            .bind(1)
            .execute(pool)
            .await
            .unwrap();
        let lanes: Vec<String> = sqlx::query_scalar(
            "select w.lane from work w join mailboxes m on m.id = w.mailbox_id order by m.position",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(lanes[0], lanes[1], "only A to Z differs");
        assert_ne!(lanes[1], lanes[2], "another letter differs");
    }
}

#[tokio::test]
async fn a_renewal_lands_on_the_pair_with_that_address() {
    let pairs = pairs_on(db().await, ["Ä", "ä"]).await;
    let (store, me, job) = (&pairs.db.store, pairs.db.me, pairs.job);
    let settings = SOURCE.replace("A@OLD", "Ä@old");
    pairs
        .connection("from", "imap", "ImapBasic", &settings)
        .await;
    pairs.put(Side::From, None, "pw-upper").await;
    assert_eq!(
        store.missing_secrets(me, job).await.unwrap(),
        [missing(
            Side::From,
            AuthMethod::ImapBasic,
            Some("ä@old.example.com")
        )]
    );
    let spec = imap("Ä@old.example.com");
    let connection = (&spec, AuthMethod::ImapBasic);
    let second = Some((pairs.b.0, &pairs.b.1));
    assert_eq!(pairs.opens(Side::From, connection, second).await, None);

    sqlx::query("update jobs set status = 'Completed', run_no = 1 where id = $1")
        .bind(job)
        .execute(&pairs.db.pool)
        .await
        .unwrap();
    let secret = SecretString::from("pw-lower");
    store
        .renew_secret(me, job, Side::From, Some(&pairs.b.1), secret)
        .await
        .unwrap();
    let written: Vec<Uuid> =
        sqlx::query_scalar("select mailbox_id from credentials where mailbox_id is not null")
            .fetch_all(&pairs.db.pool)
            .await
            .unwrap();
    assert_eq!(written, [pairs.b.0]);
    assert_eq!(store.missing_secrets(me, job).await.unwrap(), []);
}

#[tokio::test]
async fn a_secret_is_dated_when_it_is_written() {
    let pairs = pairs().await;
    let keys = keys(TEST_KEY, &[]).await;
    let mut tx = pairs.db.pool.begin().await.unwrap();
    // The second write replaces the row of the first.
    for secret in ["first", "second"] {
        let sealed = seal_new(&*keys, pairs.db.tenant, &secret.into()).await;
        put_credential(&mut tx, pairs.job, Side::From, None, sealed.unwrap())
            .await
            .unwrap();
        // `now()` is the start of the transaction, which may lie before the end of the job.
        let later: bool = sqlx::query_scalar("select created_at > now() from credentials")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert!(later, "{secret}");
    }
}

#[tokio::test]
async fn one_secret_for_all_is_never_taken_from_a_mailbox() {
    let pairs = pairs().await;
    pairs
        .connection("from", "graph", "GraphAppOAuth", APP)
        .await;
    pairs.put(Side::From, Some(pairs.a.0), "old-own").await;
    pairs.put(Side::From, None, "new-app").await;
    let app = graph();
    let connection = (&app, AuthMethod::GraphAppOAuth);
    let mailbox = Some((pairs.a.0, &pairs.a.1));
    let opened = pairs.opens(Side::From, connection, mailbox).await;
    assert_eq!(opened.as_deref(), Some("new-app"));
}

#[tokio::test]
async fn another_tenant_never_waits_for_a_job() {
    let pairs = pairs().await;
    let other = Access::Tenant(tenant(&pairs.db.pool).await);
    let mut holder = pairs.db.pool.begin().await.unwrap();
    sqlx::query("select id from jobs where id = $1 for update")
        .bind(pairs.job)
        .execute(&mut *holder)
        .await
        .unwrap();
    let renewed =
        pairs
            .db
            .store
            .renew_secret(other, pairs.job, Side::From, None, SecretString::from("no"));
    let renewed = tokio::time::timeout(Duration::from_secs(5), renewed).await;
    assert!(
        matches!(renewed, Ok(Err(StoreError::NotFound))),
        "{renewed:?}"
    );
}

#[tokio::test]
async fn a_password_goes_only_to_the_connection_it_is_stored_with() {
    let pairs = pairs().await;
    pairs.connection("from", "imap", "ImapBasic", SOURCE).await;
    // The other side stays at the old host and does not count.
    pairs.connection("to", "imap", "ImapBasic", SOURCE).await;
    pairs.put(Side::From, None, "pw-a").await;
    let old = imap("A@OLD.example.com");
    let opens = async |spec, auth| pairs.opens(Side::From, (spec, auth), None).await;
    let basic = AuthMethod::ImapBasic;
    assert_eq!(opens(&old, basic).await.as_deref(), Some("pw-a"));
    assert_eq!(opens(&old, AuthMethod::WorkMailImpersonation).await, None);

    // Another save changes the host after the caller has read the connection.
    sqlx::query("update connections set settings = settings || '{\"host\":\"new.example.com\"}' where side = 'from'")
        .execute(&pairs.db.pool)
        .await
        .unwrap();
    assert_eq!(opens(&old, basic).await, None);
    let mut new = old.clone();
    if let ConnectionSpec::Imap { host, .. } = &mut new {
        "new.example.com".clone_into(host);
    }
    assert_eq!(opens(&new, basic).await.as_deref(), Some("pw-a"));
}

/// The ways a text could show up: as it is, in base64, in hex and as a list of bytes.
fn forms(text: &str, bytes: &[u8]) -> [String; 4] {
    [
        text.to_owned(),
        STANDARD.encode(bytes),
        bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .concat(),
        format!("{bytes:?}"),
    ]
}

#[tokio::test]
async fn no_key_or_secret_in_debug_display_or_log() {
    let pairs = pairs().await;
    pairs.connection("from", "imap", "ImapBasic", SOURCE).await;
    let log = Log::default();
    let guard = log.catch();

    // The key wrapper itself has no `Debug`.
    let settings = secret_settings(Some(TEST_KEY), &[OTHER_KEY]);
    let mut texts = vec![format!("{settings:?}")];
    let keys = key_wrapper(&settings).await.unwrap();
    let secret = SecretString::from("canary-secret");
    let tenant = pairs.db.tenant;
    let sealed = seal(&*keys, tenant, CREDENTIAL, &secret).await.unwrap();
    let opened = open(&*keys, tenant, CREDENTIAL, &sealed).await.unwrap();
    texts.push(format!("{secret:?} {opened:?}"));

    let (store, me, job) = (&pairs.db.store, pairs.db.me, pairs.job);
    let renew = || store.renew_secret(me, job, Side::From, None, secret.clone());
    let refused = renew().await.unwrap_err();
    texts.push(format!("{refused} {refused:?}"));
    sqlx::query("update jobs set status = 'Completed', run_no = 1 where id = $1")
        .bind(job)
        .execute(&pairs.db.pool)
        .await
        .unwrap();
    renew().await.unwrap();
    let spec = imap("A@OLD.example.com");
    let connection = (&spec, AuthMethod::ImapBasic);
    let opened = pairs.opens(Side::From, connection, None).await;
    assert_eq!(opened.as_deref(), Some("canary-secret"));

    let broken = open(&*keys, tenant, Uuid::now_v7(), &sealed)
        .await
        .unwrap_err();
    let bad_key = format!("{TEST_KEY}{OTHER_KEY}");
    let config = refused_as_error(secret_settings(Some(&bad_key), &[])).await;
    for error in [broken, config] {
        texts.push(format!("{error} {error:?}"));
    }
    texts.push(format!(
        "{:?}",
        store.missing_secrets(me, job).await.unwrap()
    ));

    tracing::trace!("the log works");
    drop(guard);
    assert!(log.text().contains("the log works"));
    texts.push(log.text());

    let test_key: Vec<u8> = (0..32).collect();
    let hidden = [
        forms("canary-secret", b"canary-secret"),
        forms(TEST_KEY, &test_key),
        forms(OTHER_KEY, &[0x42; 32]),
    ];
    for hidden in hidden.iter().flatten() {
        for text in &texts {
            assert!(!text.contains(hidden.as_str()), "{hidden} in {text}");
        }
    }
}

#[tokio::test]
async fn the_retention_loop_leaves_a_locked_row_alone() {
    let pairs = pairs().await;
    pairs.put(Side::From, None, "locked").await;
    pairs.put(Side::To, None, "free").await;
    sqlx::query("update jobs set status = 'Completed', finished_at = now() where id = $1")
        .bind(pairs.job)
        .execute(&pairs.db.pool)
        .await
        .unwrap();
    let mut holder = pairs.db.pool.begin().await.unwrap();
    sqlx::query("select id from credentials where side = 'from' for update")
        .execute(&mut *holder)
        .await
        .unwrap();
    let round = sqlx::query(include_str!("../src/sql/old_secrets.sql")).execute(&pairs.db.pool);
    let round = tokio::time::timeout(Duration::from_secs(5), round).await;
    let deleted = round.expect("waited for a locked row").unwrap();
    assert_eq!(deleted.rows_affected(), 1);
    assert_eq!(pairs.rows().await, 1);
}
