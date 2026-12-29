//! People: accounts and their one-time codes, sign-in with its limits, and sessions.
//! The tables hold only the SHA-256 of a code or a session token.

use std::{
    net::{IpAddr, Ipv6Addr},
    time::Duration,
};

use argon2::{Argon2, PasswordHasher, PasswordVerifier, password_hash};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use emaigrator_core::{Account, TenantId, hex};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest as _, Sha256};
use sqlx::{PgExecutor, PgTransaction};
use time::OffsetDateTime;
use tokio::{sync::Semaphore, task::spawn_blocking};
use uuid::Uuid;

use crate::{
    Store, StoreError,
    jobs::{lock_install, one_tenant, tenant_id, word},
    secrets::random,
};

type R<T> = Result<T, StoreError>;

/// Tries of one address within a minute.
const ADDRESS_LIMIT: i32 = 10;
/// Failures within 15 minutes: of one account from one address, and of one account from anywhere.
const PAIR_LIMIT: i32 = 5;
const ACCOUNT_LIMIT: i32 = 50;

const INVITED: [&str; 2] = ["setup", "invite"];
const RESET: [&str; 1] = ["reset"];

/// Random bytes in the form of a hash. Checked when there is no account to check, so that the answer takes as long.
const NOBODY: &str = "$argon2id$v=19$m=19456,t=2,p=1$4SktZbp4klBuB/UsStt8sw$GxRA3EVKpWfYUdNxUFkAuToLQKwKRr3dzk6TNuHK0p4";

/// Lower case, at least 12 characters each. From `SecLists`, see `NOTICE`.
const COMMON: &str = include_str!("common_passwords.txt");

/// Each hash takes 19 MiB and a processor core.
static HASHES: Semaphore = Semaphore::const_new(4);

#[derive(Clone, Debug)]
pub struct User {
    pub id: Uuid,
    pub tenant: TenantId,
    pub email: Account,
    pub is_admin: bool,
}

/// One line of the list of people.
pub struct Person {
    pub id: Uuid,
    pub email: String,
    pub is_admin: bool,
    pub created_at: OffsetDateTime,
}

#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginError {
    /// Also for an unknown address and a locked account.
    #[error("wrong email or password")]
    Wrong,
    #[error("too many attempts")]
    Limited { retry_after: Duration },
}

/// 32 random bytes, base64url in the cookie, sha256 in the table.
#[derive(Clone)]
pub struct SessionToken(pub SecretString);

/// `None`: the password is good. Else the text for `fields.password`.
pub fn password_problem(password: &SecretString) -> Option<&'static str> {
    let password = password.expose_secret();
    if password.chars().count() < 12 {
        return Some("Use at least 12 characters.");
    }
    let common = COMMON
        .lines()
        .any(|line| line.eq_ignore_ascii_case(password));
    common.then_some("This password is on a list of common passwords. Choose another one.")
}

/// A new code or token, and what the table holds of it.
fn new_code() -> R<(SecretString, Vec<u8>)> {
    let code = SecretString::from(URL_SAFE_NO_PAD.encode(random::<32>()?));
    let hash = digest(&code);
    Ok((code, hash))
}

fn digest(code: &SecretString) -> Vec<u8> {
    Sha256::digest(code.expose_secret()).to_vec()
}

/// As `users.email` holds it.
fn stored(email: &Account) -> String {
    email.as_str().to_ascii_lowercase()
}

/// The key of the account in `auth_attempts`. With `:` and an address behind it, the key of the pair.
fn account_key(email: &str) -> String {
    format!("account:{}", hex(&Sha256::digest(email)))
}

/// The address part of every key in `auth_attempts`. IPv6: the first 48 bits, because one line can hold as many
/// addresses. The rest is zero, for example `2001:db8:1::`.
fn attempt_address(address: IpAddr) -> String {
    match address.to_canonical() {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => Ipv6Addr::from_bits(address.to_bits() >> 80 << 80).to_string(),
    }
}

/// Runs the slow work of a password. Hold no database connection meanwhile.
async fn slow<T: Send + 'static>(
    work: impl FnOnce() -> password_hash::Result<T> + Send + 'static,
) -> R<T> {
    let place = HASHES.acquire().await;
    let done = spawn_blocking(move || {
        // Kept until the work ends, also when nobody waits for it any more.
        let _place = place;
        work()
    });
    let done = done
        .await
        .map_err(|error| sqlx::Error::Decode(error.into()))?;
    Ok(done.map_err(|error| sqlx::Error::Decode(error.into()))?)
}

async fn hash(password: &SecretString) -> R<String> {
    let password = password.clone();
    slow(move || {
        let hash = Argon2::default().hash_password(password.expose_secret().as_bytes())?;
        Ok(hash.to_string())
    })
    .await
}

async fn verify(password: &SecretString, hash: String) -> R<bool> {
    let password = password.clone();
    slow(move || {
        let password = password.expose_secret().as_bytes();
        match Argon2::default().verify_password(password, hash.as_str()) {
            Err(password_hash::Error::PasswordInvalid) => Ok(false),
            checked => checked.map(|()| true),
        }
    })
    .await
}

/// `None`: `password_hash` is no longer that of the user.
async fn new_session(
    db: impl PgExecutor<'_>,
    user: Uuid,
    password_hash: &str,
) -> R<Option<SessionToken>> {
    let (token, hash) = new_code()?;
    let made = sqlx::query_file!("src/sql/new_session.sql", hash, user, password_hash)
        .fetch_optional(db)
        .await?;
    Ok(made.map(|_| SessionToken(token)))
}

impl Store {
    /// Prints nothing. Without a user, each call makes a new code, valid for 7 days, and ends the old one.
    pub async fn setup_code(&self) -> R<Option<SecretString>> {
        let (code, hash) = new_code()?;
        let mut tx = self.pool().begin().await?;
        lock_install(&mut tx).await?;
        let made = sqlx::query_file!("src/sql/new_setup_code.sql", hash)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(made.map(|_| code))
    }

    /// Setup or invite code. A used, old or unknown code is `NotFound`. `VALIDATION_FAILED`: `password_problem` has
    /// the text, or else the invite is for another address. A refusal leaves the code as it was. The account and its
    /// first session are one transaction.
    pub async fn register(
        &self,
        code: &SecretString,
        email: &Account,
        password: &SecretString,
        organization: Option<&str>,
    ) -> R<(User, SessionToken)> {
        let (code, address) = (digest(code), stored(email));
        let found = sqlx::query_file!("src/sql/open_code.sql", code, &INVITED as _)
            .fetch_optional(self.pool())
            .await?
            .ok_or(StoreError::NotFound)?;
        let is_other = found.email.is_some_and(|invited| invited != address);
        if !is_other && found.taken {
            return Err(StoreError::NotReady("EMAIL_TAKEN"));
        }
        if is_other || password_problem(password).is_some() {
            return Err(StoreError::NotReady("VALIDATION_FAILED"));
        }
        let password_hash = hash(password).await?;

        let mut tx = self.pool().begin().await?;
        lock_install(&mut tx).await?;
        let used = sqlx::query_file!("src/sql/use_code.sql", code, &INVITED as _)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        let (tenant, is_admin) = if let Some(tenant) = used.tenant_id {
            (tenant_id(tenant)?, false)
        } else {
            let closed = sqlx::query_scalar!(r#"select exists (select from users) as "any!""#)
                .fetch_one(&mut *tx)
                .await?;
            if closed {
                return Err(StoreError::NotFound);
            }
            let name = organization.map(str::trim).filter(|name| !name.is_empty());
            (
                one_tenant(&mut tx, name.unwrap_or("EMaigrator")).await?,
                true,
            )
        };
        let id = Uuid::now_v7();
        sqlx::query_file!(
            "src/sql/new_user.sql",
            id,
            tenant.get(),
            address,
            password_hash,
            is_admin
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotReady("EMAIL_TAKEN"))?;
        let token = new_session(&mut *tx, id, &password_hash).await?;
        let token = token.ok_or(sqlx::Error::RowNotFound)?;
        tx.commit().await?;
        let person = User {
            id,
            tenant,
            email: word(address)?,
            is_admin,
        };
        Ok((person, token))
    }

    /// Counts one try for this address. `login` and the route of `/auth/reset-request` start with it.
    pub async fn count_address(&self, address: IpAddr) -> R<Result<(), LoginError>> {
        let key = format!("ip:{}", attempt_address(address));
        let counted = sqlx::query_file!("src/sql/address_failure.sql", key)
            .fetch_one(self.pool())
            .await?;
        if counted.failures <= ADDRESS_LIMIT {
            return Ok(Ok(()));
        }
        // A try that had to wait for another one has an older clock than the window.
        let left = counted.retry_after.map_or(0, |left| left.microseconds);
        let left = left.clamp(1, 60_000_000).unsigned_abs();
        Ok(Err(LoginError::Limited {
            retry_after: Duration::from_micros(left),
        }))
    }

    /// Counts one try. Whether the limit still allows it.
    async fn count_account(&self, key: &str, limit: i32) -> R<bool> {
        let failures = sqlx::query_file_scalar!("src/sql/account_failure.sql", key, limit)
            .fetch_one(self.pool())
            .await?;
        Ok(failures <= limit)
    }

    /// Counts first and checks second, each step a statement of its own: tries that arrive together cannot slip through.
    pub async fn login(
        &self,
        email: &Account,
        password: &SecretString,
        address: IpAddr,
    ) -> R<Result<SessionToken, LoginError>> {
        if let Err(limited) = self.count_address(address).await? {
            return Ok(Err(limited));
        }
        let email = stored(email);
        let account = account_key(&email);
        let address = attempt_address(address);
        let pair = format!("{account}:{address}");
        // A locked pair does not count for the account: one address could else lock it for everybody.
        let open = self.count_account(&pair, PAIR_LIMIT).await?
            && self.count_account(&account, ACCOUNT_LIMIT).await?;
        let user = if open {
            sqlx::query!(
                "select id, password_hash from users where email = $1",
                email
            )
            .fetch_optional(self.pool())
            .await?
        } else {
            None
        };
        let Some(user) = user else {
            verify(password, NOBODY.to_owned()).await?;
            return Ok(Err(LoginError::Wrong));
        };
        if !verify(password, user.password_hash.clone()).await? {
            return Ok(Err(LoginError::Wrong));
        }
        let Some(token) = new_session(self.pool(), user.id, &user.password_hash).await? else {
            return Ok(Err(LoginError::Wrong));
        };

        // No transaction: a reset deletes the same rows in another order.
        for key in [&pair, &account] {
            sqlx::query!("delete from auth_attempts where key = $1", key)
                .execute(self.pool())
                .await?;
        }
        // Not deleted: the tries of other people at this address still count.
        let key = format!("ip:{address}");
        sqlx::query!(
            "update auth_attempts set failures = greatest(failures - 1, 0) where key = $1",
            key
        )
        .execute(self.pool())
        .await?;
        Ok(Ok(token))
    }

    /// Renews `last_seen_at`. 60 minutes idle, 12 hours hard.
    pub async fn session(&self, token: &SessionToken) -> R<Option<User>> {
        let found = sqlx::query_file!("src/sql/touch_session.sql", digest(&token.0))
            .fetch_optional(self.pool())
            .await?;
        let user = found.map(|row| {
            Ok(User {
                id: row.id,
                tenant: tenant_id(row.tenant_id)?,
                email: word(row.email)?,
                is_admin: row.is_admin,
            })
        });
        user.transpose()
    }

    pub async fn logout(&self, token: &SessionToken) -> R<()> {
        let hash = digest(&token.0);
        sqlx::query!("delete from sessions where token_hash = $1", hash)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Valid for 7 days, for this address only, and not longer than the account of `by`.
    pub async fn invite(&self, by: &User, email: &Account) -> R<SecretString> {
        let (code, hash) = new_code()?;
        let mut tx = self.as_admin(by).await?;
        sqlx::query_file!(
            "src/sql/new_invite.sql",
            hash,
            by.tenant.get(),
            stored(email),
            by.id
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotReady("EMAIL_TAKEN"))?;
        tx.commit().await?;
        Ok(code)
    }

    /// The tenant of `by`, the oldest account first, 500 at most.
    pub async fn people(&self, by: &User) -> R<Vec<Person>> {
        let people = sqlx::query_as!(
            Person,
            "select id, email, is_admin, created_at from users where tenant_id = $1 order by created_at, id limit 500",
            by.tenant.get()
        );
        Ok(people.fetch_all(self.pool()).await?)
    }

    /// What admins do happens one after the other. `FORBIDDEN`: `by` has lost the right since the request came.
    async fn as_admin(&self, by: &User) -> R<PgTransaction<'static>> {
        let mut tx = self.pool().begin().await?;
        lock_install(&mut tx).await?;
        let is_admin = sqlx::query_scalar!("select is_admin from users where id = $1", by.id)
            .fetch_optional(&mut *tx)
            .await?;
        if is_admin != Some(true) {
            return Err(StoreError::NotReady("FORBIDDEN"));
        }
        Ok(tx)
    }

    /// `OWN_ACCOUNT`: whoever makes a change stays an admin, so there is always one.
    async fn change_of(&self, id: Uuid, by: &User) -> R<PgTransaction<'static>> {
        let tx = self.as_admin(by).await?;
        if id == by.id {
            return Err(StoreError::NotReady("OWN_ACCOUNT"));
        }
        Ok(tx)
    }

    /// Ends no session: each request reads the right anew. `NotFound`: not in the tenant of `by`.
    pub async fn set_admin(&self, by: &User, id: Uuid, is_admin: bool) -> R<Person> {
        let mut tx = self.change_of(id, by).await?;
        let person = sqlx::query_as!(
            Person,
            "update users set is_admin = $3 where id = $1 and tenant_id = $2 returning id, email, is_admin, created_at",
            id,
            by.tenant.get(),
            is_admin
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        tx.commit().await?;
        let by = by.id;
        if is_admin {
            tracing::info!(%by, person = %id, "a person is an admin now");
        } else {
            tracing::info!(%by, person = %id, "a person is no longer an admin");
        }
        Ok(person)
    }

    /// With every session and reset code of the person, and every invite for or by them. The jobs stay. `NotFound`: not in the tenant of `by`.
    pub async fn remove_person(&self, by: &User, id: Uuid) -> R<()> {
        let mut tx = self.change_of(id, by).await?;
        let email = sqlx::query_scalar!(
            "delete from users where id = $1 and tenant_id = $2 returning email",
            id,
            by.tenant.get()
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::NotFound)?;
        // A second invite for the same address stays open when the first one is used.
        sqlx::query!(
            "delete from one_time_codes where kind = 'invite' and tenant_id = $1 and email = $2",
            by.tenant.get(),
            email
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        tracing::info!(by = %by.id, person = %id, "a person was removed");
        Ok(())
    }

    /// The stored address and the code, valid for 1 hour. The link goes to that address, never to the typed one.
    /// `None`: no such user, or enough codes for now.
    pub async fn request_reset(&self, email: &Account) -> R<Option<(Account, SecretString)>> {
        let (code, hash) = new_code()?;
        let mut tx = self.pool().begin().await?;
        // Requests that arrive together would else each see no code.
        let user = sqlx::query!(
            "select id, email from users where email = $1 for update",
            stored(email)
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(user) = user else { return Ok(None) };
        let made = sqlx::query_file!("src/sql/new_reset_code.sql", hash, user.id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        let to = word(user.email)?;
        Ok(made.map(|_| (to, code)))
    }

    /// Its link reached nobody. The code counts no more, so the person can ask again at once.
    pub async fn forget_reset(&self, code: &SecretString) -> R<()> {
        let code = digest(code);
        sqlx::query!(
            "delete from one_time_codes where code_hash = $1 and kind = 'reset'",
            code
        )
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Ends every session, every other reset code and every lock of the user. A used, old or unknown code is
    /// `NotFound`. `VALIDATION_FAILED`: `password_problem` has the text, and the code stays good.
    pub async fn reset_password(&self, code: &SecretString, password: &SecretString) -> R<()> {
        let code = digest(code);
        let user = sqlx::query_file!("src/sql/open_code.sql", code, &RESET as _)
            .fetch_optional(self.pool())
            .await?
            .and_then(|found| found.user_id)
            .ok_or(StoreError::NotFound)?;
        if password_problem(password).is_some() {
            return Err(StoreError::NotReady("VALIDATION_FAILED"));
        }
        let password_hash = hash(password).await?;

        let mut tx = self.pool().begin().await?;
        // Before the code: two codes of one user would else wait for each other.
        let email = sqlx::query_scalar!("select email from users where id = $1 for update", user)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        sqlx::query_file!("src/sql/use_code.sql", code, &RESET as _)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NotFound)?;
        sqlx::query!(
            "update users set password_hash = $2 where id = $1",
            user,
            password_hash
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!("delete from sessions where user_id = $1", user)
            .execute(&mut *tx)
            .await?;
        sqlx::query!(
            "delete from one_time_codes where user_id = $1 and kind = 'reset' and used_at is null",
            user
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "delete from auth_attempts where starts_with(key, $1)",
            account_key(&email)
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    };

    use futures_util::future::try_join_all;
    use tokio::sync::oneshot;

    use super::*;

    #[test]
    fn the_list_of_common_passwords_is_in_lower_case() {
        assert_eq!(COMMON.lines().count(), 1427);
        assert!(!COMMON.contains(|c: char| c.is_ascii_uppercase()));
    }

    #[test]
    fn an_address_counts_as_its_network() {
        for (address, counted) in [
            ("203.0.113.7", "203.0.113.7"),
            ("::ffff:203.0.113.7", "203.0.113.7"),
            ("2001:db8:1:a::1", "2001:db8:1::"),
            ("2001:db8:1:ffff:ffff:ffff:ffff:ffff", "2001:db8:1::"),
            ("2001:db8:2::1", "2001:db8:2::"),
            ("::1", "::"),
        ] {
            assert_eq!(attempt_address(address.parse().unwrap()), counted);
        }
    }

    #[tokio::test]
    async fn nobody_takes_as_long_as_somebody() {
        let somebody = hash(&"correct horse battery staple".into()).await.unwrap();
        let numbers = |hash: &str| hash.rsplitn(3, '$').last().map(ToOwned::to_owned);
        assert_eq!(
            numbers(&somebody).unwrap(),
            "$argon2id$v=19$m=19456,t=2,p=1"
        );
        assert_eq!(numbers(NOBODY), numbers(&somebody));
        assert_eq!(NOBODY.len(), somebody.len());
        assert!(!verify(&"".into(), NOBODY.to_owned()).await.unwrap());
    }

    #[tokio::test]
    async fn four_hashes_run_at_once_and_no_more() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        static FOUR: Barrier = Barrier::new(4);
        let work = || {
            let running = RUNNING.fetch_add(1, SeqCst) + 1;
            FOUR.wait();
            RUNNING.fetch_sub(1, SeqCst);
            Ok(running)
        };
        let seen = try_join_all((0..40).map(|_| slow(work))).await.unwrap();
        assert_eq!(seen.into_iter().max(), Some(4));
    }

    #[tokio::test]
    async fn a_hash_that_nobody_waits_for_keeps_its_place() {
        let (end, ended) = mpsc::channel::<()>();
        let (start, started) = oneshot::channel();
        let left = tokio::spawn(slow(move || {
            start.send(()).unwrap();
            Ok(ended.recv())
        }));
        started.await.unwrap();
        left.abort();
        assert!(left.await.unwrap_err().is_cancelled());
        assert!(HASHES.try_acquire_many(4).is_err());
        drop(end);
        drop(HASHES.acquire_many(4).await.unwrap());
    }
}
