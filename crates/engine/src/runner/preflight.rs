//! The scan before a run: the folders and the size of every message of every mailbox of a job. It
//! only reads, and keeps nothing but sums.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    slice::from_ref,
};

use emaigrator_core::{
    Access, Account, ErrorClass, Folder, Limits, ListItem, ListQuery, MailError, MailSource, Plan,
    ProviderId, ScannedFolder, ScannedMailbox, Side, SourceCaps, Window, analyze,
    destination_limits, in_scope,
};
use futures_util::{StreamExt, stream};
use tokio::{
    sync::OnceCell,
    time::{Instant, sleep},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Engine, LeaseGuard, R, Timing,
    mailbox::{endpoint, failure, wanted},
    retry_wait, server_away, sql_state,
};
use crate::{
    Job, Mailbox, StoreError,
    control::{self, ring},
    queue::{self, Given, Leased},
};

/// What the estimate counts for a message without a size. It is a usual message, not the largest one:
/// that one is the guess of the memory budget of a run.
const ESTIMATED_SIZE: u64 = 75_000;

/// So many pairs that end one after the other with the same `Unavailable` mean that the server is away, and not
/// only some mailboxes of it. Each one waits minutes, so a scan of hundreds stops there.
const AWAY: usize = 5;

/// The limit of one mailbox. It comes at once and says nothing about the server.
const LIMIT: &str = "imap:limit";

/// What the first sign-in to a new account said, when it was refused for good. All pairs of an IMAP
/// destination go into one account, and some servers lock it after a few wrong passwords: so the
/// others wait for the first one, and nothing that was refused is sent again.
type SignIn = OnceCell<Option<MailError>>;

fn lowercase(account: &Account) -> String {
    account.as_str().to_ascii_lowercase()
}

/// Any database error: the scan is tried again.
fn database(error: impl Into<StoreError>) -> MailError {
    let error = error.into();
    tracing::warn!(code = sql_state(&error), "a scan stops: {error}");
    failure(ErrorClass::Unavailable, "engine:unreachable")
}

impl Engine {
    /// One claimed scan: under its lease until it ends, the lease is lost, `stop` fires or the scan
    /// is out of date.
    #[tracing::instrument(name = "scan", skip_all, fields(job = %lease.job))]
    pub(super) async fn preflight(&self, lease: &Leased, stop: &CancellationToken) -> R<()> {
        let timing = self.timing;
        let (pool, renewed) = (self.store.pool().clone(), lease.clone());
        let guard = LeaseGuard::start(lease.since, timing, move || {
            let (pool, lease) = (pool.clone(), renewed.clone());
            async move { queue::heartbeat(&pool, &lease, timing.lease).await }
        });
        // An order that was taken back before this claim opens no server.
        if self.is_out_of_date(lease).await {
            return self.in_lease(self.finish_item(lease)).await;
        }
        let scanned = tokio::select! {
            biased;
            () = guard.lost() => {
                tracing::warn!(job = %lease.job, "the lease of a scan is lost, nothing is written");
                return Ok(());
            }
            // A scan only reads, so the next one can begin again.
            () = stop.cancelled() => return self.in_lease(self.give_back(lease)).await,
            // The scan and its source are dropped: nobody reads for an order that was taken back.
            () = self.out_of_date(lease) => return self.in_lease(self.finish_item(lease)).await,
            scanned = scan(self, lease) => scanned,
        };
        // A long scan is not thrown away for one lost connection. Without the lease the end writes nothing.
        // An error that outlasts a lease costs an attempt: the lease runs out, as after a crash.
        let mut failing_since = None;
        while let Err(error) = self.in_lease(self.end_scan(lease, &scanned)).await {
            let (job, code) = (lease.job, sql_state(&error));
            let since = *failing_since.get_or_insert_with(|| {
                tracing::warn!(%job, code, "the end of a scan is not stored: {error}");
                Instant::now()
            });
            if since.elapsed() < self.timing.lease {
                tokio::select! {
                    biased;
                    () = guard.lost() => {}
                    () = sleep(self.timing.poll) => continue,
                }
            }
            tracing::error!(%job, code, "the end of a scan is given up: {error}");
            break;
        }
        Ok(())
    }

    /// The job is not in `PreFlight` with the number of this scan any more. `false` after a database
    /// error: the next look asks again.
    async fn is_out_of_date(&self, lease: &Leased) -> bool {
        let job = sqlx::query_file!("src/sql/job_get.sql", lease.job, None::<Uuid>)
            .fetch_optional(self.store.pool());
        let job = self.in_lease(async { Ok(job.await?) }).await;
        job.is_ok_and(|job| {
            job.is_none_or(|job| job.status != "PreFlight" || job.preflight_no != lease.run_no)
        })
    }

    /// Looks every `poll`, ends when the scan is out of date.
    async fn out_of_date(&self, lease: &Leased) {
        loop {
            sleep(self.timing.poll).await;
            if self.is_out_of_date(lease).await {
                return;
            }
        }
    }

    async fn finish_item(&self, lease: &Leased) -> R<()> {
        queue::complete(&mut *self.store.pool().acquire().await?, lease).await?;
        Ok(())
    }

    /// One transaction: the end of the scan in the job, and the end of its work item. Without the
    /// lease nothing of it stays.
    async fn end_scan(&self, lease: &Leased, scanned: &Scanned) -> R<()> {
        let job = lease.job;
        let mut tx = self.store.pool().begin().await?;
        // `lock_job`, before the work item (CONTRACTS section 5).
        sqlx::query_file!("src/sql/lock_job.sql", job)
            .fetch_optional(&mut *tx)
            .await?;
        // `result`: what the job gets, `None` when the scan is tried again. `held`: the lease.
        let (result, held) = match &scanned.plan {
            // A server or the database is away: `again` made this of the fourth passing fault.
            Err(error) if matches!(error.class, ErrorClass::Unavailable) => {
                let waits = &self.timing.unit_waits;
                let before = usize::try_from(lease.attempt - 1).unwrap_or(0);
                let wait = waits[before.min(waits.len() - 1)];
                let given = queue::retry_later(&mut tx, lease, &error.code, wait).await?;
                if given == Some(Given::Ready) {
                    tracing::warn!(%job, code = %error.code, "a scan is tried again later");
                }
                let is_dead = given == Some(Given::Dead);
                (is_dead.then_some(Err(&error.code)), given.is_some())
            }
            ended => {
                let done = queue::complete(&mut tx, lease).await?;
                (Some(ended.as_ref().map_err(|e| &e.code)), done.is_some())
            }
        };
        if !held {
            return Ok(());
        }
        // What a refused mailbox said holds for the next try too: its password is not sent again.
        let (ids, codes): (Vec<_>, Vec<_>) = scanned
            .errors
            .iter()
            .map(|(id, error)| {
                let is_noted =
                    |e: &&MailError| result.is_some() || matches!(e.class, ErrorClass::Fatal);
                let noted = error.as_ref().filter(is_noted);
                (*id, noted.map(|error| error.code.as_str().to_owned()))
            })
            .unzip();
        sqlx::query_file!(
            "src/sql/note_mailbox_errors.sql",
            job,
            &ids,
            &codes as _,
            lease.run_no
        )
        .execute(&mut *tx)
        .await?;
        // `false` also when the scan is out of date: cancelled, or started anew.
        let stored = match result {
            Some(result) => control::finish_preflight(&mut tx, job, lease.run_no, result).await?,
            None => false,
        };
        ring(&mut tx, "em_events", &job.to_string()).await?;
        tx.commit().await?;
        if let Some(Err(code)) = result
            && stored
        {
            tracing::error!(%job, %code, "the scan failed");
        }
        Ok(())
    }
}

/// What a scan found.
pub(super) struct Scanned {
    /// The error is that of the first pair that was away, because then the scan is tried again. Else of the first failed one.
    plan: Result<Plan, MailError>,
    /// The error of each mailbox of the job. `None`: nothing is known against it.
    errors: Vec<(Uuid, Option<MailError>)>,
}

/// Reads every mailbox of the job and says what a run would do. Writes nothing.
async fn scan(engine: &Engine, lease: &Leased) -> Scanned {
    let scanned = scan_pairs(engine, lease).await;
    scanned.unwrap_or_else(|error| Scanned {
        plan: Err(error),
        errors: Vec::new(),
    })
}

/// At most `max_mailboxes` pairs at once. `Err`: none was opened.
async fn scan_pairs(engine: &Engine, lease: &Leased) -> Result<Scanned, MailError> {
    let store = &engine.store;
    let job = engine.in_lease(store.job(Access::System, lease.job)).await;
    let job = &job.map_err(database)?;
    let known = |side: Option<ProviderId>| {
        side.ok_or_else(|| database(sqlx::Error::Decode("no provider".into())))
    };
    let (from, to) = (known(job.from)?, known(job.to)?);
    let mailboxes = store.mailboxes(Access::System, lease.job);
    let mailboxes = engine.in_lease(mailboxes).await.map_err(database)?;
    let limits = &destination_limits(to);
    let is_away = |error: &MailError| matches!(error.class, ErrorClass::Unavailable);
    // What an earlier try of this scan has noted: a scan that stops early must not lose it.
    let noted = |mailbox: &Mailbox| {
        let code = mailbox.error_code.clone()?;
        let class = ErrorClass::Fatal;
        Some(MailError { class, code })
    };
    let mut errors: Vec<_> = mailboxes.iter().map(|one| (one.id, noted(one))).collect();
    let sign_ins = mailboxes
        .iter()
        .map(|one| (lowercase(&one.dest), SignIn::new()));
    let sign_ins: &HashMap<_, _> = &sign_ins.collect();
    let pairs = (0..).zip(mailboxes).map(|(at, mailbox)| async move {
        let noted = noted(&mailbox);
        let is_noted = noted.is_some();
        let found = match noted {
            Some(error) => Err(error),
            None => {
                let sign_in = &sign_ins[&lowercase(&mailbox.dest)];
                scan_mailbox(engine, job, limits, mailbox, sign_in).await
            }
        };
        (at, is_noted, found)
    });
    let mut pairs = stream::iter(pairs).buffer_unordered(engine.settings.max_mailboxes);
    let (mut scanned, mut failed) = (BTreeMap::new(), BTreeMap::new());
    // The last code of `Unavailable`, and how many pairs in a row ended with it.
    let mut away = (None, 0);
    while let Some((at, is_noted, found)) = pairs.next().await {
        let error = match found {
            Ok(found) => {
                scanned.insert(at, found);
                away = (None, 0);
                continue;
            }
            Err(error) => error,
        };
        // The job gets one code only: this line says which pair it was.
        let (id, note): &mut (Uuid, Option<MailError>) = &mut errors[at];
        let (job, code) = (lease.job, &error.code);
        tracing::warn!(%job, mailbox = %id, %code, "the scan of a mailbox failed");
        *note = Some(error.clone());
        let is_server = is_away(&error) && code.side().0 != LIMIT;
        let last = is_server.then(|| error.code.clone());
        away = match last {
            // Nobody asked the server.
            _ if is_noted => away,
            Some(code) if away.0.as_ref() == Some(&code) => (Some(code), away.1 + 1),
            last => (last, 1),
        };
        failed.insert(at, error.clone());
        if let (Some(code), AWAY) = &away {
            tracing::warn!(%job, %code, "a scan stops: the server is away");
            // Nobody looked at the others, so none of them counts as good.
            for (at, (_, note)) in errors.iter_mut().enumerate() {
                if !scanned.contains_key(&at) && note.is_none() {
                    *note = Some(error.clone());
                }
            }
            break;
        }
    }
    let first = failed.values().find(|error| is_away(error));
    let plan = match first.or_else(|| failed.values().next()) {
        Some(first) => Err(first.clone()),
        None => Ok(analyze(
            from,
            to,
            &scanned.into_values().collect::<Vec<_>>(),
        )),
    };
    Ok(Scanned { plan, errors })
}

/// Runs a call again after a throttle or a passing fault: neither costs the scan an attempt
/// (CONTRACTS section 6). The `select!` of `preflight` ends a wait.
async fn again<T, F>(timing: &Timing, call: impl Fn() -> F) -> Result<T, MailError>
where
    F: Future<Output = Result<T, MailError>>,
{
    let mut failures = 0;
    loop {
        let error = match call().await {
            Ok(done) => return Ok(done),
            Err(error) => error,
        };
        let wait = retry_wait(timing, error, &mut failures).map_err(server_away)?;
        sleep(wait).await;
    }
}

/// Both ends of one pair. Their sessions are closed on return: a test of the connection waits for them.
async fn scan_mailbox(
    engine: &Engine,
    job: &Job,
    limits: &Limits,
    mailbox: Mailbox,
    sign_in: &SignIn,
) -> Result<ScannedMailbox, MailError> {
    let at = async |side, account| {
        let pair = (mailbox.id, account);
        let at = endpoint(&engine.store, job.tenant, job.id, side, pair);
        // It may ask a key service, within the time of a query.
        let at = engine.in_lease(async { Ok(at.await) }).await;
        at.map_err(database)?
    };
    let from = at(Side::From, &mailbox.source).await?;
    let to = at(Side::To, &mailbox.dest).await?;
    let timing = &engine.timing;
    // Two servers of one kind refuse with the same codes.
    let is_one_kind = job.from == job.to;
    let of = |side| {
        move |mut error: MailError| {
            if is_one_kind && !error.code.as_str().starts_with("engine:") {
                error.code = error.code.of(side);
            }
            error
        }
    };
    let (of_old, of_new) = (of(Side::From), of(Side::To));
    let source = again(timing, || engine.connectors.source(&from)).await;
    let source = source.map_err(of_old)?;
    let open = || again(timing, || engine.connectors.destination(&to));
    let mut first = None;
    let refused = sign_in.get_or_init(async || {
        let refused = first.insert(open().await).as_ref().err();
        let refused = refused.filter(|error| matches!(error.class, ErrorClass::Fatal));
        refused.cloned()
    });
    let refused = refused.await.clone();
    let dest = match (first, refused) {
        (Some(opened), _) => opened,
        (None, Some(refused)) => Err(refused),
        (None, None) => open().await,
    };
    let dest = dest.map_err(of_new)?;
    let listed = again(timing, || source.list_folders()).await;
    let listed = listed.map_err(of_old)?;
    let (mut hidden, listed): (Vec<_>, Vec<_>) = listed.into_iter().partition(|it| it.hidden);
    // Opening can cost no request: only a read shows that the mailbox is there and that this sign-in may see it.
    let seen = again(timing, || dest.list_folders()).await;
    seen.map_err(of_new)?;
    drop(dest);

    let scope_missing = job
        .include
        .iter()
        .chain(&job.exclude)
        .filter(|&entry| {
            let mut all = listed.iter().chain(&hidden);
            !all.any(|folder| in_scope(&folder.path, from_ref(entry), &[]))
        })
        .cloned()
        .collect();
    hidden.retain(|folder| in_scope(&folder.path, &job.include, &job.exclude));
    let window = Window {
        since: job.since,
        before: job.before,
    };
    // Without a date range the numbers of the folder list say enough, and a listing may cost hours.
    let sized = source.caps().cheap_listing || window != Window::default();
    let mut folders = Vec::new();
    for folder in listed {
        if !in_scope(&folder.path, &job.include, &job.exclude) {
            continue;
        }
        let counted = match folder.count {
            _ if !folder.selectable => Ok(empty(folder.clone())),
            Some(messages) if !sized => Ok(ScannedFolder {
                messages,
                bytes: messages * ESTIMATED_SIZE,
                ..empty(folder.clone())
            }),
            _ => again(timing, || count(&*source, &folder, window, limits)).await,
        };
        let found = match counted {
            Ok(found) => found,
            // It vanished: an empty folder (CONTRACTS section 6).
            Err(error) if matches!(error.class, ErrorClass::Gone) => empty(folder),
            Err(error) if matches!(error.class, ErrorClass::Rejected) => {
                let (job, mailbox, code) = (job.id, mailbox.id, &error.code);
                tracing::warn!(%job, %mailbox, %code, "a folder is left out of the scan");
                let mut refused = empty(Folder {
                    selectable: false,
                    ..folder
                });
                refused.refused = true;
                refused
            }
            Err(error) => return Err(of_old(error)),
        };
        folders.push(found);
    }
    Ok(ScannedMailbox {
        mailbox_id: mailbox.id,
        source: mailbox.source,
        dest: mailbox.dest,
        caps_missing: missing(source.caps(), sized),
        scope_missing,
        folders,
        hidden,
    })
}

fn empty(folder: Folder) -> ScannedFolder {
    ScannedFolder {
        folder,
        messages: 0,
        bytes: 0,
        too_large: 0,
        large: 0,
        refused: false,
    }
}

/// What a run would copy from this folder. The stream is dropped on return.
async fn count(
    source: &dyn MailSource,
    folder: &Folder,
    window: Window,
    limits: &Limits,
) -> Result<ScannedFolder, MailError> {
    use emaigrator_core::IssueType as I;
    let query = ListQuery {
        window,
        attachments: false,
    };
    let mut found = empty(folder.clone());
    let mut items = source.list_messages(folder, query);
    while let Some(item) = items.next().await {
        let size = match item? {
            ListItem::Message(meta) if wanted(&meta, window) => meta.size,
            ListItem::Message(_) => continue,
            ListItem::Unreadable { .. } => None,
        };
        let size = size.unwrap_or(ESTIMATED_SIZE);
        found.messages += 1;
        found.bytes += size;
        match limits.size_issue(size) {
            Some(I::MessageTooLarge) => found.too_large += 1,
            Some(I::MessageLarge) => found.large += 1,
            _ => {}
        }
    }
    Ok(found)
}

/// The names of what the source cannot supply. `sized`: this scan saw the size of each message.
fn missing(caps: SourceCaps, sized: bool) -> BTreeSet<&'static str> {
    // Taken apart, so that a new capability does not compile until it is here.
    let SourceCaps {
        flags,
        received_date,
        date_filter,
        counts,
        attachments,
        cheap_listing: _,
        ids_survive_moves: _,
    } = caps;
    [
        (flags, "flags"),
        (received_date, "received_date"),
        (date_filter, "date_filter"),
        (counts, "counts"),
        (attachments, "attachments"),
        (sized, "message_sizes_before_the_copy"),
    ]
    .into_iter()
    .filter_map(|(has, name)| (!has).then_some(name))
    .collect()
}
