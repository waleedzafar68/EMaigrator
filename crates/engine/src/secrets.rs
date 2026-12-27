//! Secrets at rest: envelope version 1 (CONTRACTS section 7) and the rows of `credentials`.
//! No text here carries a key or a secret, and no key type has `Debug`.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use emaigrator_connectors::ConnectionSpec;
use emaigrator_core::{
    Access, Account, Action, AuthMethod, JobStatus, SecretMode, SecretSettings, Side, TenantId,
    allowed_from,
};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest as _, Sha256};
use sqlx::{PgConnection, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Job, Store, StoreError,
    jobs::{read_job, word},
};

const VERSION: u8 = 1;
const MASTER: &str = "secrets.master_key";
const PREVIOUS: &str = "secrets.previous_keys";
/// The code of a mailbox or a connection test when the key service is away or refuses.
pub(crate) const KEY_SERVICE: &str = "engine:key-service";

#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    #[error("{0}")]
    Config(String),
    /// The envelope is damaged. A job that meets it ends, and an ended job loses its passwords: never
    /// for a state that a person can put right.
    #[error("cannot open the envelope")]
    Broken,
    #[error("key service unavailable")]
    Unavailable,
}

#[async_trait]
pub trait KeyWrapper: Send + Sync {
    /// 1 to 64 ASCII characters. Local key: first 16 hex characters of sha256(key).
    fn key_id(&self) -> &str;
    /// A service on the network. `Store::ready` does not ask it.
    fn is_remote(&self) -> bool {
        false
    }
    /// Without a question to a service. `Config`: a changed setting is the reason, and an envelope
    /// with this key id opens again when the setting is back.
    fn knows(&self, _key_id: &str) -> Result<(), SecretError> {
        Ok(())
    }
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError>;
    async fn unwrap(
        &self,
        key_id: &str,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, SecretError>;
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], SecretError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| SecretError::Unavailable)?;
    Ok(bytes)
}

/// AES-256-GCM. Every failure is the same `Broken`, without a reason.
fn encrypt(
    key: &[u8; 32],
    nonce: [u8; 12],
    msg: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, SecretError> {
    Aes256Gcm::new(key.into())
        .encrypt(&Nonce::from(nonce), Payload { msg, aad })
        .map_err(|_| SecretError::Broken)
}

fn decrypt(
    key: &[u8; 32],
    nonce: [u8; 12],
    msg: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SecretError> {
    Aes256Gcm::new(key.into())
        .decrypt(&Nonce::from(nonce), Payload { msg, aad })
        .map(Zeroizing::new)
        .map_err(|_| SecretError::Broken)
}

/// The form of the id of a local key.
pub(crate) fn is_local_id(key_id: &str) -> bool {
    key_id.len() == 16
        && key_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The form of a version of a key in Azure Key Vault, which is the id of that key. Such an id also goes
/// into a path, so nothing else may pass.
pub(crate) fn is_version(key_id: &str) -> bool {
    key_id.len() == 32 && key_id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

struct Key {
    id: String,
    bytes: Zeroizing<[u8; 32]>,
}

impl Key {
    /// `setting` is named in the error, the value never is.
    fn parse(setting: &str, value: &SecretString) -> Result<Self, SecretError> {
        let refuse = |problem| SecretError::Config(format!("{setting}: {problem}"));
        let decoded = STANDARD.decode(value.expose_secret()).map(Zeroizing::new);
        let bytes = decoded
            .ok()
            .and_then(|decoded| <[u8; 32]>::try_from(decoded.as_slice()).ok())
            .map(Zeroizing::new)
            .ok_or_else(|| refuse("must be the base64 of exactly 32 bytes"))?;
        // The default of v0.1.0, which everybody can read.
        if *bytes == [0; 32] {
            return Err(refuse("is the public example key, make a new one"));
        }
        let digest = Sha256::digest(*bytes);
        let id = u64::from_be_bytes(std::array::from_fn(|at| digest[at]));
        let id = format!("{id:016x}");
        Ok(Self { id, bytes })
    }
}

/// For a program that only reads: it asks for no key, and nothing is sealed or opened with it.
pub struct NoKey;

#[async_trait]
impl KeyWrapper for NoKey {
    fn key_id(&self) -> &'static str {
        "none"
    }
    /// So `Store::ready` does not try it.
    fn is_remote(&self) -> bool {
        true
    }
    async fn wrap(&self, _: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        Err(SecretError::Unavailable)
    }
    async fn unwrap(&self, _: &str, _: &[u8]) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        Err(SecretError::Unavailable)
    }
}

/// The master key, then the older keys that may still open envelopes.
struct LocalKey(Vec<Key>);

impl LocalKey {
    fn find(&self, key_id: &str) -> Result<&Key, SecretError> {
        let key = self.0.iter().find(|key| key.id == key_id);
        key.ok_or_else(|| {
            if is_version(key_id) {
                SecretError::Config(
                    "secrets.mode: the stored passwords were locked by a key in Azure Key Vault, set it \
                     back to AzureKeyVault"
                        .into(),
                )
            } else if is_local_id(key_id) {
                SecretError::Config(format!(
                    "{MASTER}: the stored passwords were locked with another key, put the old key back or \
                     add it to {PREVIOUS}"
                ))
            } else {
                SecretError::Broken
            }
        })
    }
}

#[async_trait]
impl KeyWrapper for LocalKey {
    fn key_id(&self) -> &str {
        &self.0[0].id
    }

    fn knows(&self, key_id: &str) -> Result<(), SecretError> {
        self.find(key_id).map(drop)
    }

    /// Nonce, then the sealed data key. The key id is the associated data.
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        let master = &self.0[0];
        let nonce = random()?;
        let sealed = encrypt(&master.bytes, nonce, data_key, master.id.as_bytes())?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    async fn unwrap(
        &self,
        key_id: &str,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        let key = self.find(key_id)?;
        let (nonce, sealed) = wrapped.split_first_chunk().ok_or(SecretError::Broken)?;
        let data_key = decrypt(&key.bytes, *nonce, sealed, key_id.as_bytes())?;
        <[u8; 32]>::try_from(data_key.as_slice())
            .map(Zeroizing::new)
            .map_err(|_| SecretError::Broken)
    }
}

/// Builds the wrapper and proves it with one wrap and unwrap (G-49, G-135).
pub async fn key_wrapper(settings: &SecretSettings) -> Result<Arc<dyn KeyWrapper>, SecretError> {
    if settings.mode == SecretMode::AzureKeyVault {
        #[cfg(feature = "key-vault")]
        return vault(settings).await;
        #[cfg(not(feature = "key-vault"))]
        return Err(SecretError::Config(
            "secrets.mode: this program was built without AzureKeyVault".into(),
        ));
    }
    let master = settings.master_key.as_ref();
    let master = master.filter(|key| !key.expose_secret().is_empty());
    let master = master.ok_or_else(|| {
        SecretError::Config(format!(
            "{MASTER}: is missing; set it to the base64 of 32 random bytes, or set secrets.mode to \
             AzureKeyVault and secrets.key_url to the address of a key"
        ))
    })?;
    let mut keys = vec![Key::parse(MASTER, master)?];
    for previous in &settings.previous_keys {
        keys.push(Key::parse(PREVIOUS, previous)?);
    }
    let keys = LocalKey(keys);
    let data_key = Zeroizing::new(random()?);
    let wrapped = keys.wrap(&data_key).await?;
    if *keys.unwrap(keys.key_id(), &wrapped).await? != *data_key {
        return Err(SecretError::Broken);
    }
    Ok(Arc::new(keys))
}

#[cfg(feature = "key-vault")]
async fn vault(settings: &SecretSettings) -> Result<Arc<dyn KeyWrapper>, SecretError> {
    use crate::keyvault::{KeyVault, credential};
    let key_url = settings.key_url.as_deref();
    let key_url =
        key_url.ok_or_else(|| SecretError::Config("secrets.key_url: is missing".into()))?;
    let sign_in = credential(|name| std::env::var(name).ok(), None)?;
    tracing::info!("the sign-in at Azure Key Vault: {}", sign_in.name);
    // In a box: the futures of the client are large, and every command would carry them.
    let vault = Box::pin(KeyVault::connect(key_url, sign_in, None)).await?;
    Ok(Arc::new(vault))
}

/// The associated data of the payload: the envelope opens only in its own row.
fn row_of(tenant: TenantId, credential: Uuid) -> [u8; 32] {
    let mut row = [0; 32];
    row[..16].copy_from_slice(tenant.get().as_bytes());
    row[16..].copy_from_slice(credential.as_bytes());
    row
}

/// Envelope v1, CONTRACTS section 7.
pub async fn seal(
    keys: &dyn KeyWrapper,
    tenant: TenantId,
    credential: Uuid,
    secret: &SecretString,
) -> Result<Vec<u8>, SecretError> {
    let data_key = Zeroizing::new(random()?);
    let wrapped = keys.wrap(&data_key).await?;
    let id = keys.key_id().as_bytes();
    // A key service that breaks these two limits cannot be written down.
    let id_length = u8::try_from(id.len()).map_err(|_| SecretError::Unavailable)?;
    let wrapped_length = u16::try_from(wrapped.len()).map_err(|_| SecretError::Unavailable)?;
    let nonce = random()?;
    let payload = encrypt(
        &data_key,
        nonce,
        secret.expose_secret().as_bytes(),
        &row_of(tenant, credential),
    )?;
    Ok([
        &[VERSION, id_length],
        id,
        &wrapped_length.to_be_bytes(),
        &wrapped,
        &nonce,
        &payload,
    ]
    .concat())
}

struct Envelope<'a> {
    key_id: &'a str,
    wrapped: &'a [u8],
    nonce: [u8; 12],
    payload: &'a [u8],
}

/// `None` for anything that is not a whole version 1 envelope.
fn parse(sealed: &[u8]) -> Option<Envelope<'_>> {
    let (&[version, id_length], rest) = sealed.split_first_chunk()?;
    let (key_id, rest) = rest.split_at_checked(id_length.into())?;
    let (&wrapped_length, rest) = rest.split_first_chunk()?;
    let (wrapped, rest) = rest.split_at_checked(u16::from_be_bytes(wrapped_length).into())?;
    let (&nonce, payload) = rest.split_first_chunk()?;
    (version == VERSION).then_some(Envelope {
        key_id: std::str::from_utf8(key_id).ok()?,
        wrapped,
        nonce,
        payload,
    })
}

/// The answer of a service on the network is no key, or not the one of this password.
pub(crate) fn does_not_open() -> SecretError {
    SecretError::Config(
        "the key service answered, but what it gave does not open the stored password".into(),
    )
}

pub async fn open(
    keys: &dyn KeyWrapper,
    tenant: TenantId,
    credential: Uuid,
    sealed: &[u8],
) -> Result<SecretString, SecretError> {
    let envelope = parse(sealed).ok_or(SecretError::Broken)?;
    let data_key = keys.unwrap(envelope.key_id, envelope.wrapped).await?;
    let plain = decrypt(
        &data_key,
        envelope.nonce,
        envelope.payload,
        &row_of(tenant, credential),
    );
    // What a service on the network gave for a data key is no proof of damage, so nothing ends.
    let plain = plain.map_err(|broken| {
        if keys.is_remote() {
            does_not_open()
        } else {
            broken
        }
    })?;
    let text = std::str::from_utf8(&plain).map_err(|_| SecretError::Broken)?;
    Ok(text.into())
}

// ---------- rows ----------

/// What a run still needs. `mailbox` `None`: the secret of the connection. `Some`: that mailbox's own secret.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MissingSecret {
    pub side: Side,
    pub provider: emaigrator_core::ProviderId,
    pub auth: AuthMethod,
    pub mailbox: Option<Account>,
}

/// The word of the `side` column.
pub(crate) fn column(side: Side) -> &'static str {
    match side {
        Side::From => "from",
        Side::To => "to",
    }
}

/// CONTRACTS section 3, "Same address": only A to Z is folded, as `lower(x collate "C")` does in SQL.
fn same_account(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
}

/// A new credential id and the secret sealed for it: the id is part of the sealed data. Call it
/// before the transaction, so that no lock waits for a key service on the network.
#[doc(hidden)]
pub async fn seal_new(
    keys: &dyn KeyWrapper,
    tenant: TenantId,
    secret: &SecretString,
) -> Result<(Uuid, Vec<u8>), SecretError> {
    let id = Uuid::now_v7();
    Ok((id, seal(keys, tenant, id, secret).await?))
}

/// Passwords that are sealed at the same time. A key service has a limit for each second.
const SEALED_AT_ONCE: usize = 8;

/// `seal_new` for each, in the same order. `None` stays `None`.
pub(crate) async fn seal_all(
    keys: &dyn KeyWrapper,
    tenant: TenantId,
    secrets: impl Iterator<Item = Option<&SecretString>>,
) -> Result<Vec<Option<(Uuid, Vec<u8>)>>, SecretError> {
    let sealed = secrets.map(|secret| async move {
        match secret {
            Some(secret) => seal_new(keys, tenant, secret).await.map(Some),
            None => Ok(None),
        }
    });
    // Collected first: the compiler cannot prove `Send` for the closure inside a stream.
    let sealed: Vec<_> = sealed.collect();
    let sealed = stream::iter(sealed).buffered(SEALED_AT_ONCE);
    sealed.try_collect().await
}

/// `sealed`: from `seal_new`. A new secret for the source connection replaces the one that the list of pairs has for
/// the same account: the one typed last wins.
#[doc(hidden)]
pub async fn put_credential(
    conn: &mut PgConnection,
    job: Uuid,
    side: Side,
    mailbox: Option<Uuid>,
    (id, sealed): (Uuid, Vec<u8>),
) -> Result<(), StoreError> {
    sqlx::query_file!(
        "src/sql/put_credential.sql",
        id,
        job,
        column(side),
        mailbox,
        sealed,
        None::<OffsetDateTime>
    )
    .execute(&mut *conn)
    .await?;
    if side == Side::From && mailbox.is_none() {
        sqlx::query_file!("src/sql/drop_own_secret.sql", job)
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// The one place that decides R-36: the method opens many mailboxes, or this mailbox is the
/// connection's own account, where only the letter case of A to Z may differ.
fn may_lend((spec, auth): (&ConnectionSpec, AuthMethod), mailbox: &Account) -> bool {
    !auth.one_secret_per_mailbox()
        || spec
            .default_account()
            .is_some_and(|own| same_account(own.as_str(), mailbox.as_str()))
}

/// `None`, or a method with one secret for all: the secret of the connection. `Some`: the mailbox's
/// own secret, else the one of the connection if `may_lend` allows it. Nothing found, or `connection`
/// is not the stored one any more: `SecretError::Broken`.
#[doc(hidden)]
pub async fn credential_for(
    store: &Store,
    tenant: TenantId,
    job: Uuid,
    side: Side,
    connection: (&ConnectionSpec, AuthMethod),
    mailbox: Option<(Uuid, &Account)>,
) -> Result<(Uuid, SecretString), StoreError> {
    let lend = mailbox.is_none_or(|(_, account)| may_lend(connection, account));
    let own = mailbox.filter(|_| connection.1.one_secret_per_mailbox());
    let row = sqlx::query_file!(
        "src/sql/credential_for.sql",
        job,
        column(side),
        own.map(|(id, _)| id),
        lend,
        // The stored word of a method is the name of its variant.
        format!("{:?}", connection.1),
        Json(connection.0) as _
    )
    .fetch_optional(store.pool())
    .await?
    .ok_or(SecretError::Broken)?;
    let secret = open(&*store.keys, tenant, row.id, &row.sealed).await?;
    Ok((row.id, secret))
}

/// The passwords of one job, or of all, that were locked with a key that these settings do not have: how
/// their envelopes begin, how many there are, and the setting to look at. `None`: the key id is damaged,
/// and no setting helps.
async fn other_keys(
    conn: &mut PgConnection,
    keys: &dyn KeyWrapper,
    job: Option<Uuid>,
) -> Result<Vec<(Vec<u8>, i64, Option<String>)>, StoreError> {
    let rows = sqlx::query_file!("src/sql/key_ids.sql", job)
        .fetch_all(conn)
        .await?;
    let other = rows.into_iter().filter_map(|row| {
        match keys.knows(&String::from_utf8_lossy(&row.head[2..])) {
            Err(SecretError::Config(setting)) => Some((row.head, row.passwords, Some(setting))),
            Err(SecretError::Broken) => Some((row.head, row.passwords, None)),
            _ => None,
        }
    });
    Ok(other.collect())
}

/// How the envelopes of this job begin that no key fits: they count as missing, and are never deleted for that.
async fn lost_heads(
    conn: &mut PgConnection,
    keys: &dyn KeyWrapper,
    job: Uuid,
) -> Result<Vec<Vec<u8>>, StoreError> {
    let other = other_keys(conn, keys, Some(job)).await?;
    Ok(other.into_iter().map(|(head, ..)| head).collect())
}

/// `Store::missing_secrets` for a caller that already holds the lock of the job (03.5).
#[doc(hidden)]
pub async fn missing(
    conn: &mut PgConnection,
    keys: &dyn KeyWrapper,
    job: Uuid,
) -> Result<Vec<MissingSecret>, StoreError> {
    use AuthMethod as A;
    // No wildcard: a new method does not compile until it has its place here.
    let after = |auth: &A| match auth {
        A::ImapBasic => Some(A::GraphAppOAuth),
        A::GraphAppOAuth => Some(A::GmailServiceAccountDwd),
        A::GmailServiceAccountDwd => Some(A::WorkMailImpersonation),
        A::WorkMailImpersonation => None,
    };
    let per_mailbox: Vec<String> = std::iter::successors(Some(A::ImapBasic), after)
        .filter(|auth| auth.one_secret_per_mailbox())
        // The stored word of a method is the name of its variant.
        .map(|auth| format!("{auth:?}"))
        .collect();
    let lost = lost_heads(&mut *conn, keys, job).await?;
    let rows = sqlx::query_file!("src/sql/missing_secrets.sql", job, &per_mailbox, &lost)
        .fetch_all(conn)
        .await?;
    let missing = rows.into_iter().map(|row| {
        // A union: `sqlx` cannot tell that these three are never null.
        let text = |column: Option<String>| {
            column.ok_or_else(|| sqlx::Error::Decode("null in a connection".into()))
        };
        Ok(MissingSecret {
            side: word(text(row.side)?)?,
            provider: word(text(row.provider)?)?,
            auth: word(text(row.auth)?)?,
            mailbox: row.mailbox.map(word).transpose()?,
        })
    });
    Ok(missing.collect::<Result<_, sqlx::Error>>()?)
}

/// CONTRACTS section 7: same provider, method, host and account. Port and TLS mode do not count.
#[doc(hidden)]
pub fn keeps_secret<'a>(
    old: (&'a ConnectionSpec, AuthMethod),
    new: (&'a ConnectionSpec, AuthMethod),
) -> bool {
    use ConnectionSpec as C;
    let same_host = match (old.0, new.0) {
        (C::WorkMail { region: a, .. }, C::WorkMail { region: b, .. }) => a == b,
        (C::Imap { host: a, .. }, C::Imap { host: b, .. }) => a.eq_ignore_ascii_case(b),
        (
            C::Graph {
                tenant_id,
                client_id,
                ..
            },
            C::Graph {
                tenant_id: new_tenant,
                client_id: new_client,
                ..
            },
        ) => tenant_id == new_tenant && client_id == new_client,
        (C::Gmail { .. }, C::Gmail { .. }) => true,
        _ => false,
    };
    old.1 == new.1 && same_host && same_default_account(old.0, new.0)
}

pub(crate) fn same_default_account(old: &ConnectionSpec, new: &ConnectionSpec) -> bool {
    // No account is the empty text, which no `Account` is.
    let [old, new] = [old, new].map(|spec| spec.default_account().map_or("", Account::as_str));
    same_account(old, new)
}

/// Whether `renew_secret` takes a secret for this job. A job that can never run again takes none.
pub fn takes_new_secret(job: &Job) -> Result<(), StoreError> {
    let ran = job.status != JobStatus::Cancelled || job.run_no > 0;
    if !ran || !allowed_from(Action::RenewSecret).contains(&job.status) {
        return Err(StoreError::InvalidState(job.status));
    }
    if job.data_deleted_at.is_some() {
        return Err(StoreError::NotReady("DATA_DELETED"));
    }
    Ok(())
}

impl Store {
    /// One line in the log when stored passwords, of this job or of all, were locked with a key that these
    /// settings do not have. Their jobs only wait, so nobody would look for the reason.
    pub async fn look_for_other_keys(&self, job: Option<Uuid>) -> Result<(), StoreError> {
        let mut conn = self.pool().acquire().await?;
        let mut locked = BTreeMap::new();
        for (_, passwords, setting) in other_keys(&mut conn, &*self.keys, job).await? {
            if let Some(setting) = setting {
                *locked.entry(setting).or_insert(0) += passwords;
            }
        }
        for (setting, passwords) in locked {
            tracing::warn!("{passwords} stored passwords do not open: {setting}");
        }
        Ok(())
    }

    /// Empty: a run may start. `start_preflight`, `approve`, `rerun` and `reconcile` answer
    /// `CONNECTION_NOT_TESTED` when it is not (R-36).
    pub async fn missing_secrets(
        &self,
        access: Access,
        job: Uuid,
    ) -> Result<Vec<MissingSecret>, StoreError> {
        // `NotFound` for a job of another tenant. The statement has no tenant of its own.
        self.job(access, job).await?;
        missing(&mut *self.pool().acquire().await?, &*self.keys, job).await
    }

    /// The pairs with a password of their own that a key fits and that is not over its days.
    pub async fn own_secrets(
        &self,
        access: Access,
        job: Uuid,
    ) -> Result<HashSet<Uuid>, StoreError> {
        // `NotFound` for a job of another tenant. The statement has no tenant of its own.
        self.job(access, job).await?;
        let mut conn = self.pool().acquire().await?;
        let lost = lost_heads(&mut conn, &*self.keys, job).await?;
        let own = sqlx::query_file!("src/sql/own_secrets.sql", job, &lost)
            .fetch_all(&mut *conn)
            .await?;
        Ok(own.into_iter().filter_map(|row| row.mailbox_id).collect())
    }

    /// Finished jobs only, else `InvalidState`; also for a job that was cancelled before its first run. Same connection, new envelope. The status stays.
    pub async fn renew_secret(
        &self,
        access: Access,
        job: Uuid,
        side: Side,
        mailbox: Option<&Account>,
        secret: SecretString,
    ) -> Result<(), StoreError> {
        let one = vec![(side, mailbox.cloned(), secret)];
        self.renew_secrets(access, job, one).await
    }

    /// Like `renew_secret` for each of them, in one transaction: an error stores none.
    pub async fn renew_secrets(
        &self,
        access: Access,
        job: Uuid,
        mut secrets: Vec<(Side, Option<Account>, SecretString)>,
    ) -> Result<(), StoreError> {
        // Before the lock: another tenant neither waits for the job nor holds it.
        let found = self.job(access, job).await?;
        takes_new_secret(&found)?;
        // Those of the connections last, so they win over a list that came with them.
        secrets.sort_by_key(|(_, mailbox, _)| mailbox.is_none());
        let typed = secrets.iter().map(|(.., secret)| Some(secret));
        let sealed = seal_all(&*self.keys, found.tenant, typed).await?;
        let mut tx = self.pool().begin().await?;
        sqlx::query_file!("src/sql/lock_job.sql", job)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        takes_new_secret(&read_job(&mut *tx, access, job).await?)?;
        let pairs = sqlx::query_file!("src/sql/mailboxes_of.sql", &[job])
            .fetch_all(&mut *tx)
            .await?;
        // CONTRACTS section 3, "Same address".
        let pairs: HashMap<_, _> = pairs
            .into_iter()
            .map(|pair| (pair.source_account.to_ascii_lowercase(), pair.id))
            .collect();
        for ((side, mailbox, _), sealed) in secrets.into_iter().zip(sealed.into_iter().flatten()) {
            let mailbox = match mailbox {
                None => None,
                // Only the source side has a secret for each pair.
                Some(address) if side == Side::From => {
                    let pair = pairs.get(&address.as_str().to_ascii_lowercase());
                    Some(*pair.ok_or(StoreError::NotFound)?)
                }
                Some(_) => return Err(StoreError::NotFound),
            };
            put_credential(&mut tx, job, side, mailbox, sealed).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
