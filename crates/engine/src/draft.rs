//! The edits of a job before its approval. Each one is a transaction that begins with `lock_job`.

use std::collections::{HashMap, HashSet};

use emaigrator_connectors::ConnectionSpec;
use emaigrator_core::{
    Access, Account, Action, AuthMethod, ErrorCode, FolderPath, JobStatus, Mode, ProviderId, Side,
};
use secrecy::SecretString;
use sqlx::{PgConnection, PgTransaction, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    Job, Store, StoreError,
    control::{allowed, begin, commit, lowercase, ring, stop},
    jobs::word,
    secrets::{
        column, keeps_secret, missing, put_credential, same_default_account, seal_all, seal_new,
    },
    store::decode,
};

type R<T> = Result<T, StoreError>;

const REFUSED: StoreError = StoreError::NotReady("VALIDATION_FAILED");

#[derive(Clone, Debug)]
pub struct NewConnection {
    pub side: Side,
    pub auth: AuthMethod,
    pub spec: ConnectionSpec,
    /// `None` keeps the stored one, only when provider, method, host and account are the same (G-134).
    pub secret: Option<SecretString>,
}

#[derive(Clone, Debug)]
pub struct Scope {
    pub is_batch: bool,
    /// Empty without batch: the accounts of the two connections, read in the same transaction. One is missing: `VALIDATION_FAILED`.
    pub pairs: Vec<Pair>,
    pub include: Vec<FolderPath>,
    pub exclude: Vec<FolderPath>,
    pub since: Option<OffsetDateTime>,
    pub before: Option<OffsetDateTime>,
    pub store_subjects: bool,
    pub keep_secrets_until: Option<OffsetDateTime>,
    /// The source connection that the passwords of the pairs were typed for. Needed with a `source_secret`, and the stored one must be the same by `keeps_secret`.
    pub typed_for: Option<(ConnectionSpec, AuthMethod)>,
}

/// `source_secret`: only for providers without one admin credential (G-63).
#[derive(Clone, Debug)]
pub struct Pair {
    pub source: Account,
    pub dest: Account,
    pub source_secret: Option<SecretString>,
}

/// The end of every edit: back to Draft, without the plan and the answers to it. `step`: the floor of `wizard_step`.
async fn edited(mut tx: PgTransaction<'_>, access: Access, job: Uuid, step: i32) -> R<Job> {
    sqlx::query_file!("src/sql/to_draft.sql", job, step)
        .execute(&mut *tx)
        .await?;
    sqlx::query_file!("src/sql/drop_fixes.sql", job)
        .execute(&mut *tx)
        .await?;
    commit(tx, access, job).await
}

/// The connection of one side as it is stored.
pub(crate) async fn stored(
    conn: &mut PgConnection,
    job: Uuid,
    side: Side,
) -> R<Option<(ConnectionSpec, AuthMethod)>> {
    let sides = sqlx::query_file!("src/sql/connections_of.sql", job)
        .fetch_all(conn)
        .await?;
    let Some(row) = sides.into_iter().find(|row| row.side == column(side)) else {
        return Ok(None);
    };
    Ok(Some((decode(row.settings)?, word(row.auth)?)))
}

/// The account of the connection of one side.
async fn account_of(conn: &mut PgConnection, job: Uuid, side: Side) -> R<Account> {
    let found = stored(conn, job, side).await?;
    let account = found.and_then(|(spec, _)| spec.default_account().cloned());
    account.ok_or(REFUSED)
}

/// A form in an old tab holds passwords that were typed for the server before.
async fn typed_here(conn: &mut PgConnection, job: Uuid, scope: &Scope) -> R<()> {
    if scope.pairs.iter().all(|pair| pair.source_secret.is_none()) {
        return Ok(());
    }
    let source = stored(conn, job, Side::From).await?;
    let is_same = source.zip(scope.typed_for.as_ref()).is_some_and(
        |((stored, method), (typed, typed_method))| {
            keeps_secret((&stored, method), (typed, *typed_method))
        },
    );
    is_same.then_some(()).ok_or(REFUSED)
}

/// The connection of one side, its secret, and the passwords of its pairs.
async fn drop_side(conn: &mut PgConnection, job: Uuid, side: Side) -> R<()> {
    sqlx::query_file!("src/sql/drop_side.sql", job, column(side))
        .execute(conn)
        .await?;
    Ok(())
}

impl Store {
    pub async fn set_providers(
        &self,
        access: Access,
        job: Uuid,
        from: ProviderId,
        to: ProviderId,
    ) -> R<Job> {
        let (mut tx, found) = begin(self, access, job, Action::Edit).await?;
        let words = (lowercase(from), lowercase(to));
        sqlx::query_file!("src/sql/set_providers.sql", job, words.0, words.1)
            .execute(&mut *tx)
            .await?;
        if found.from != Some(from) {
            drop_side(&mut tx, job, Side::From).await?;
        }
        if found.to != Some(to) {
            drop_side(&mut tx, job, Side::To).await?;
        }
        edited(tx, access, job, 2).await
    }

    pub async fn set_mode(&self, access: Access, job: Uuid, mode: Mode) -> R<Job> {
        let (mut tx, _) = begin(self, access, job, Action::Edit).await?;
        sqlx::query_file!("src/sql/set_mode.sql", job, lowercase(mode))
            .execute(&mut *tx)
            .await?;
        edited(tx, access, job, 2).await
    }

    pub async fn set_connection(
        &self,
        access: Access,
        job: Uuid,
        connection: NewConnection,
    ) -> R<Job> {
        let NewConnection {
            side,
            auth,
            spec,
            secret,
        } = connection;
        // Sealed before the lock. `begin` looks at the state once more.
        let sealed = match &secret {
            Some(secret) => {
                let found = self.job(access, job).await?;
                allowed(&found, Action::Edit)?;
                Some(seal_new(&*self.keys, found.tenant, secret).await?)
            }
            None => None,
        };
        let (mut tx, found) = begin(self, access, job, Action::Edit).await?;
        let provider = match side {
            Side::From => found.from,
            Side::To => found.to,
        };
        if provider != Some(spec.provider()) {
            return Err(REFUSED);
        }
        let old = stored(&mut tx, job, side).await?;
        let kept = old
            .as_ref()
            .is_some_and(|(old, method)| keeps_secret((old, *method), (&spec, auth)));
        if secret.is_none() {
            // The sweep takes the secret of a Draft of 30 days. Then there is nothing to keep.
            let all = missing(&mut tx, &*self.keys, job).await?;
            let gone = all.iter().any(|m| m.side == side && m.mailbox.is_none());
            if !kept || gone {
                return Err(REFUSED);
            }
        }
        let same_account = old
            .as_ref()
            .is_some_and(|(old, _)| same_default_account(old, &spec));
        // Unchanged: the result of its test stays.
        if secret.is_some() || old.is_none_or(|old| old != (spec.clone(), auth)) {
            if !kept {
                // The passwords of the pairs were typed for the old server.
                drop_side(&mut tx, job, side).await?;
            }
            sqlx::query_file!(
                "src/sql/save_connection.sql",
                job,
                column(side),
                lowercase(spec.provider()),
                // The stored word of a method is the name of its variant.
                format!("{auth:?}"),
                Json(&spec) as _
            )
            .execute(&mut *tx)
            .await
            .map_err(checked)?;
            sqlx::query_file!("src/sql/forget_errors.sql", job)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(sealed) = sealed {
            put_credential(&mut tx, job, side, None, sealed).await?;
        }
        if !found.is_batch && !same_account {
            // Else the job would copy from or to the account of before.
            sqlx::query_file!("src/sql/forget_mailbox.sql", job)
                .execute(&mut *tx)
                .await?;
        }
        edited(tx, access, job, 2).await
    }

    /// `tested`: what was tested, with the id that `credential_for` gave. `false`: the connection or its secret changed meanwhile, nothing is stored.
    /// The status stays.
    pub async fn save_test(
        &self,
        access: Access,
        job: Uuid,
        side: Side,
        tested: (&ConnectionSpec, Uuid),
        result: Result<(), ErrorCode>,
    ) -> R<bool> {
        let (mut tx, _) = begin(self, access, job, Action::Edit).await?;
        let code = result.as_ref().err().map(ErrorCode::as_str);
        let (spec, credential) = tested;
        let saved = sqlx::query_file!(
            "src/sql/save_test.sql",
            job,
            column(side),
            result.is_ok(),
            code,
            Json(spec) as _,
            credential
        )
        .execute(&mut *tx)
        .await?;
        if saved.rows_affected() == 0 {
            return Ok(false);
        }
        // The event streams compare it.
        sqlx::query_file!("src/sql/raise_version.sql", job)
            .execute(&mut *tx)
            .await?;
        commit(tx, access, job).await?;
        Ok(true)
    }

    /// Source accounts that need no new password: the connection's own and those of `kept_secrets`, without those that no
    /// key opens.
    /// `None`: nothing to check, because one secret opens every mailbox or the source is not connected yet.
    pub async fn accounts_with_secret(&self, access: Access, job: Uuid) -> R<Option<Vec<Account>>> {
        // `NotFound` for a job of another tenant. The statements have no tenant of their own.
        self.job(access, job).await?;
        let mut conn = self.pool().acquire().await?;
        let source = stored(&mut conn, job, Side::From).await?;
        let Some((spec, _)) = source.filter(|(_, auth)| auth.one_secret_per_mailbox()) else {
            return Ok(None);
        };
        let mut accounts: Vec<_> = spec.default_account().cloned().into_iter().collect();
        for kept in sqlx::query_file!("src/sql/kept_secrets.sql", job)
            .fetch_all(&mut *conn)
            .await?
        {
            accounts.push(word(kept.source.unwrap_or_default())?);
        }
        // Such a password stays for the day its key is back, but nothing opens with it now.
        let lost = missing(&mut conn, &*self.keys, job).await?.into_iter();
        let lost = lost.filter(|one| one.side == Side::From);
        let lost: HashSet<_> = lost
            .filter_map(|one| Some(one.mailbox?.as_str().to_ascii_lowercase()))
            .collect();
        accounts.retain(|one| !lost.contains(&one.as_str().to_ascii_lowercase()));
        Ok(Some(accounts))
    }

    /// Replaces the mailboxes. A pair without a new password keeps the one that is stored for its source address.
    pub async fn set_scope(&self, access: Access, job: Uuid, mut scope: Scope) -> R<Job> {
        // Sealed before the lock. `begin` looks at the state once more.
        let found = self.job(access, job).await?;
        allowed(&found, Action::Edit)?;
        typed_here(&mut *self.pool().acquire().await?, job, &scope).await?;
        let typed = scope.pairs.iter().map(|pair| pair.source_secret.as_ref());
        let sealed = seal_all(&*self.keys, found.tenant, typed).await?;
        let (mut tx, _) = begin(self, access, job, Action::Edit).await?;
        if scope.pairs.is_empty() && !scope.is_batch {
            scope.pairs.push(Pair {
                source: account_of(&mut tx, job, Side::From).await?,
                dest: account_of(&mut tx, job, Side::To).await?,
                source_secret: None,
            });
        }
        typed_here(&mut tx, job, &scope).await?;
        sqlx::query_file!(
            "src/sql/set_scope.sql",
            job,
            scope.is_batch,
            Json(&scope.include) as _,
            Json(&scope.exclude) as _,
            scope.since,
            scope.before,
            scope.store_subjects,
            scope.keep_secrets_until
        )
        .execute(&mut *tx)
        .await
        .map_err(checked)?;
        // The passwords go with the rows of the mailboxes.
        let kept = sqlx::query_file!("src/sql/kept_secrets.sql", job)
            .fetch_all(&mut *tx)
            .await?;
        let kept: HashMap<_, _> = kept
            .into_iter()
            .map(|row| {
                (
                    row.source.unwrap_or_default(),
                    (row.id, row.sealed, row.created_at),
                )
            })
            .collect();
        sqlx::query_file!("src/sql/clear_mailboxes.sql", job)
            .execute(&mut *tx)
            .await?;
        // Shorter only by the one pair that was added above, which has no password.
        let mut sealed = sealed.into_iter();
        for (position, pair) in (1..).zip(&scope.pairs) {
            let id = Uuid::now_v7();
            let (source, dest) = (pair.source.as_str(), pair.dest.as_str());
            sqlx::query_file!("src/sql/add_mailbox.sql", id, job, position, source, dest)
                .execute(&mut *tx)
                .await
                .map_err(checked)?;
            if let Some(sealed) = sealed.next().flatten() {
                put_credential(&mut tx, job, Side::From, Some(id), sealed).await?;
            } else if let Some((credential, sealed, created_at)) =
                kept.get(&source.to_ascii_lowercase())
            {
                // With its old id, which is a part of the sealed data.
                sqlx::query_file!(
                    "src/sql/put_credential.sql",
                    credential,
                    job,
                    column(Side::From),
                    Some(id),
                    sealed,
                    Some(*created_at)
                )
                .execute(&mut *tx)
                .await?;
            }
        }
        edited(tx, access, job, 3).await
    }

    /// Draft: the job and all its rows are deleted. Else the same as `cancel`.
    pub async fn discard(&self, access: Access, job: Uuid) -> R<()> {
        let (mut tx, found) = begin(self, access, job, Action::Discard).await?;
        if found.status == JobStatus::Draft {
            sqlx::query_file!("src/sql/delete_job.sql", job)
                .execute(&mut *tx)
                .await?;
            ring(&mut tx, "em_events", &job.to_string()).await?;
            tx.commit().await?;
        } else {
            stop(&mut tx, &found).await?;
            commit(tx, access, job).await?;
        }
        Ok(())
    }
}

/// A date range, a list of pairs or a NUL that PostgreSQL refuses is input that the caller should have checked.
fn checked(error: sqlx::Error) -> StoreError {
    let refused = error.as_database_error().is_some_and(|error| {
        error.is_check_violation()
            || error.is_unique_violation()
            || error.code().as_deref() == Some("22P05")
    });
    if refused { REFUSED } else { error.into() }
}
