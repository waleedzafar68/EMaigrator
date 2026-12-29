//! What a user does with a job, and how a mailbox leaves its worker.
//! Every transaction here and in `draft.rs` begins with `lock_job`, and changes all or nothing.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Debug,
    time::Duration,
};

use emaigrator_core::{
    Access, Action, ErrorCode, Folder, FolderFix, FolderPath, FolderRole, Issue, IssueType,
    JobStatus, MailboxStatus, Mode, Plan, ProviderId, RemediationAction, allowed_from, has_unseen,
    resolve_destinations,
};
use sqlx::{
    PgConnection, PgTransaction,
    types::{Json, JsonValue},
};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    Counts, Job, KeyWrapper, Store, StoreError,
    finish::close_job,
    jobs::{read_job, word},
    ledger,
    queue::{self, Dead, Given, Kind, Leased, Wish},
    secrets::{KEY_SERVICE, missing},
};

type R<T> = Result<T, StoreError>;

const NOT_TESTED: &str = "CONNECTION_NOT_TESTED";
const PLAN_CHANGED: &str = "PLAN_CHANGED";
const UNRESOLVED: &str = "UNRESOLVED_ISSUES";
const GAVE_UP: &str = "engine:worker-gave-up";
/// The wait after a program error, the first one of `retry_later`.
const AGAIN: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct Resolution {
    pub issue_id: String,
    pub action: RemediationAction,
    pub new_name: Option<String>,
}

/// What is wrong with the answers of an approval. `wrong`: a text by issue id. `missing`: ids of issues that still need an answer.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct BadAnswers {
    pub wrong: BTreeMap<String, String>,
    pub missing: Vec<String>,
}

/// The only check of the answers. `approve` calls it inside its lock, the route calls it to name the wrong fields.
/// `Ok`: the fixes by mailbox.
pub fn check_answers(
    to: ProviderId,
    plan: &Plan,
    answers: &[Resolution],
) -> Result<Vec<(Uuid, FolderFix)>, BadAnswers> {
    let open = || plan.issues.iter().filter(|issue| !issue.options.is_empty());
    let issues: HashMap<_, _> = open().map(|issue| (issue.id.as_str(), issue)).collect();
    let merged: HashSet<_> = answers
        .iter()
        .filter(|answer| answer.action == RemediationAction::MergeFolder)
        .filter_map(|answer| issues.get(answer.issue_id.as_str()))
        // A reserved name further down is the one of the first folder, and this folder is not merged.
        .filter(|issue| {
            issue.issue_type == IssueType::FolderCollision
                || issue.issue_type == IssueType::ReservedFolderName && issue.path.depth() == 1
        })
        .map(|issue| (issue.mailbox_id, &issue.path))
        .collect();
    let mut answered = HashSet::new();
    let mut names = HashMap::new();
    let mut given: BTreeMap<Uuid, Vec<(&Issue, FolderFix)>> = BTreeMap::new();
    let mut bad = BadAnswers::default();
    for answer in answers {
        let id = answer.issue_id.as_str();
        let checked = 'check: {
            let Some(&issue) = issues.get(id) else {
                break 'check Err("No open issue has this id.");
            };
            if !answered.insert(id) {
                break 'check Err("This issue has more than one answer.");
            }
            if !issue.options.contains(&answer.action) {
                break 'check Err("This action is not an option for this issue.");
            }
            let mut new_name = None;
            if answer.action == RemediationAction::RenameFolder {
                let name = answer.new_name.as_deref().unwrap_or_default().trim();
                if name.is_empty() {
                    break 'check Err("This folder needs a new name.");
                }
                if has_unseen(name) {
                    break 'check Err(
                        "The new name has a character that cannot be seen, for example a line break. Type the name again.",
                    );
                }
                let folder = (issue.mailbox_id, &issue.path);
                if merged.contains(&folder) {
                    break 'check Err("This folder is merged, so it cannot get a new name.");
                }
                if *names.entry(folder).or_insert(name) != name {
                    break 'check Err("This folder has two different new names.");
                }
                new_name = Some(name.to_owned());
            } else if answer.new_name.is_some() {
                break 'check Err(
                    "This action takes no new name. Leave the name out, or rename the folder.",
                );
            }
            let fix = FolderFix {
                source: issue.path.clone(),
                action: answer.action,
                new_name,
            };
            Ok((issue, fix))
        };
        match checked {
            Ok((issue, fix)) => given
                .entry(issue.mailbox_id)
                .or_default()
                .push((issue, fix)),
            Err(text) => {
                bad.wrong.insert(id.to_owned(), text.to_owned());
            }
        }
    }
    let missing = open().filter(|issue| !answered.contains(issue.id.as_str()));
    bad.missing = missing.map(|issue| issue.id.clone()).collect();
    if bad == BadAnswers::default() {
        for (mailbox, answers) in &given {
            let all = plan.folders.get(mailbox).map(Vec::as_slice);
            bad.wrong.append(&mut clashes(to, all, answers));
        }
    }
    if bad != BadAnswers::default() {
        return Err(bad);
    }
    Ok(given
        .into_iter()
        .flat_map(|(mailbox, fixes)| fixes.into_iter().map(move |(_, fix)| (mailbox, fix)))
        .filter(|(_, fix)| names_a_folder(fix.action))
        .collect())
}

/// The other actions are about messages.
fn names_a_folder(action: RemediationAction) -> bool {
    use RemediationAction as A;
    matches!(
        action,
        A::FlattenFolder | A::SanitizeFolderName | A::RenameFolder | A::MergeFolder
    )
}

/// What the destination says to the new names of one mailbox, by issue id. `all`: every folder of the
/// mailbox. A plan from before that field has only the folders that somebody was asked about.
fn clashes(
    to: ProviderId,
    all: Option<&[FolderPath]>,
    answers: &[(&Issue, FolderFix)],
) -> BTreeMap<String, String> {
    let mut seen = HashSet::new();
    let asked = answers.iter().map(|(issue, _)| &issue.path);
    let paths: Vec<_> = all.map_or_else(
        || asked.filter(|&path| seen.insert(path)).collect(),
        |all| all.iter().collect(),
    );
    let folders: Vec<_> = paths
        .iter()
        .map(|&path| Folder {
            path: path.clone(),
            native: String::new(),
            role: FolderRole::None,
            selectable: true,
            hidden: false,
            count: None,
        })
        .collect();
    let fixes: Vec<_> = answers.iter().map(|(_, fix)| fix.clone()).collect();
    let by_text: HashMap<_, _> = paths.iter().map(|&path| (path.to_string(), path)).collect();
    // Only answers about a folder above or below the fault can have a rank. To ask all of them for each fault
    // takes seconds when thousands of names clash.
    let mut about: HashMap<&[String], Vec<_>> = HashMap::new();
    let mut within: HashMap<&[String], Vec<_>> = HashMap::new();
    for answer in answers {
        let source = answer.1.source.segments();
        about.entry(source).or_default().push(answer);
        for depth in 0..=source.len() {
            within.entry(&source[..depth]).or_default().push(answer);
        }
    }
    let mut wrong = BTreeMap::new();
    for fault in resolve_destinations(to, &folders, &fixes)
        .err()
        .unwrap_or_default()
    {
        // A clash names the other folder in quotes.
        let quoted = fault.description.split_once('"').map(|(_, rest)| rest);
        let other = quoted
            .and_then(|rest| rest.rsplit_once('"'))
            .filter(|_| fault.issue_type == IssueType::FolderCollision)
            .and_then(|(text, _)| by_text.get(text));
        // Nobody may have been asked about the folder with the fault. A path that is too long: the longest
        // new name in it. Else the new name of the folder or of its nearest parent, then the same for the
        // other folder, then another answer about its name, then the answers below it. A new name that
        // moves both folders comes last: it is the cause only when it leaves so little room that names are cut.
        let rank = |fix: &FolderFix| {
            let renames = fix.action == RemediationAction::RenameFolder;
            let moves =
                |path: &FolderPath| renames && path.segments().starts_with(fix.source.segments());
            let (this, that) = (moves(&fault.path), other.is_some_and(|path| moves(path)));
            let below = fix.source.segments().starts_with(fault.path.segments());
            let length = Reverse(fix.new_name.as_ref().map_or(0, |name| name.chars().count()));
            if fault.issue_type == IssueType::FolderPathTooLong && (this || renames && below) {
                Some((0, length))
            } else if this != that {
                Some((u8::from(that), Reverse(fix.source.depth())))
            } else if this {
                Some((4, length))
            } else if !names_a_folder(fix.action) {
                None
            } else if fix.source == fault.path {
                Some((2, Reverse(0)))
            } else {
                below.then_some((3, Reverse(0)))
            }
        };
        let paths = [Some(&fault.path), other.copied()].into_iter().flatten();
        let above = paths.map(FolderPath::segments);
        let above = above.flat_map(|path| (0..=path.len()).map(|depth| &path[..depth]));
        let above = above.filter_map(|path| about.get(path));
        let near = above.chain(within.get(fault.path.segments()));
        let ranked = near
            .flatten()
            .filter_map(|(issue, fix)| Some((rank(fix)?, issue)));
        let ranked: Vec<_> = ranked.collect();
        let first = ranked.iter().map(|(rank, _)| *rank).min();
        let blamed = ranked.iter().filter(|(rank, _)| Some(*rank) == first);
        let blamed = blamed.map(|(_, issue)| *issue);
        // No case without a rank is known. One answer is named then, so that the refusal is not lost.
        let lost = answers.iter().map(|(issue, _)| issue);
        let lost = lost.take(usize::from(first.is_none()));
        for issue in blamed.chain(lost) {
            wrong.insert(issue.id.clone(), fault.description.clone());
        }
    }
    wrong
}

/// The stored word of a provider or a mode is the name of its variant in lower case.
pub(crate) fn lowercase(variant: impl Debug) -> String {
    format!("{variant:?}").to_lowercase()
}

/// `lock_job`: what the user wants now, and the number of the run.
pub(crate) async fn lock(conn: &mut PgConnection, job: Uuid) -> R<Option<(Wish, i32)>> {
    let row = sqlx::query_file!("src/sql/lock_job.sql", job)
        .fetch_optional(conn)
        .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some((word(row.desired_state)?, row.run_no)))
}

/// The start of every action: the lock, then the job as it is under the lock. `InvalidState` outside `allowed_from`.
pub(crate) async fn begin(
    store: &Store,
    access: Access,
    job: Uuid,
    action: Action,
) -> R<(PgTransaction<'_>, Job)> {
    // Before the lock: another tenant neither waits for the job nor holds it.
    store.job(access, job).await?;
    let mut tx = store.pool().begin().await?;
    lock(&mut tx, job).await?.ok_or(StoreError::NotFound)?;
    let found = read_job(&mut *tx, access, job).await?;
    allowed(&found, action)?;
    Ok((tx, found))
}

pub(crate) fn allowed(job: &Job, action: Action) -> R<()> {
    if !allowed_from(action).contains(&job.status) {
        return Err(StoreError::InvalidState(job.status));
    }
    Ok(())
}

pub(crate) async fn ring(conn: &mut PgConnection, channel: &str, payload: &str) -> R<()> {
    sqlx::query_file!("src/sql/doorbell.sql", channel, payload)
        .execute(conn)
        .await?;
    Ok(())
}

/// The end of every action: the changed job, the bell of the event streams, the commit.
pub(crate) async fn commit(mut tx: PgTransaction<'_>, access: Access, job: Uuid) -> R<Job> {
    let changed = read_job(&mut *tx, access, job).await?;
    ring(&mut tx, "em_events", &job.to_string()).await?;
    tx.commit().await?;
    Ok(changed)
}

/// What a job from Draft needs before a server is asked for mail.
async fn is_complete(conn: &mut PgConnection, keys: &dyn KeyWrapper, job: Uuid) -> R<()> {
    let sides = sqlx::query_file!("src/sql/connections_of.sql", job)
        .fetch_all(&mut *conn)
        .await?;
    let tested = sides.iter().filter(|side| side.test_ok == Some(true));
    if tested.count() < 2 || !missing(conn, keys, job).await?.is_empty() {
        return Err(StoreError::NotReady(NOT_TESTED));
    }
    let mailboxes = sqlx::query_file!("src/sql/mailboxes_of.sql", &[job])
        .fetch_all(conn)
        .await?;
    if mailboxes.is_empty() {
        return Err(StoreError::NotReady("NO_MAILBOXES"));
    }
    Ok(())
}

/// The end of `approve`, `rerun` and `reconcile`: the job is Running and its work is queued in one commit.
async fn start(
    mut tx: PgTransaction<'_>,
    access: Access,
    found: &Job,
    action: Action,
    mode: Mode,
) -> R<Job> {
    // The stored word of a status is the name of its variant.
    let from = allowed_from(action).iter();
    let from: Vec<_> = from.map(|status| format!("{status:?}")).collect();
    let run = sqlx::query_file_scalar!("src/sql/start_run.sql", found.id, lowercase(mode), &from)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::InvalidState(found.status))?;
    sqlx::query_file!("src/sql/reset_mailboxes.sql", found.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query_file!("src/sql/enqueue_run.sql", found.id, run)
        .execute(&mut *tx)
        .await?;
    sqlx::query_file!("src/sql/raise_step.sql", found.id, 5)
        .execute(&mut *tx)
        .await?;
    ring(&mut tx, "em_work", "").await?;
    commit(tx, access, found.id).await
}

/// After `begin`. Before the approval all ends here. Later each mailbox that a worker holds ends itself.
pub(crate) async fn stop(conn: &mut PgConnection, found: &Job) -> R<()> {
    let job = found.id;
    let row = sqlx::query_file!("src/sql/cancel.sql", job)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(StoreError::InvalidState(found.status))?;
    let closed = sqlx::query_file!("src/sql/cancel_idle.sql", job)
        .fetch_all(&mut *conn)
        .await?;
    // Only these: a cancel must not read the whole ledger of a large batch.
    let died: Vec<_> = closed
        .iter()
        .filter(|row| row.died)
        .map(|row| row.id)
        .collect();
    sqlx::query_file!("src/sql/recount.sql", &died)
        .execute(&mut *conn)
        .await?;
    if word::<JobStatus>(row.status)? == JobStatus::Cancelled {
        // `cancel_idle` finds a mailbox by its work item, and these never had one.
        sqlx::query_file!("src/sql/cancel_unstarted.sql", job)
            .execute(&mut *conn)
            .await?;
        sqlx::query_file!("src/sql/drop_secrets.sql", job)
            .execute(conn)
            .await?;
    } else {
        close_job(conn, job).await?;
    }
    Ok(())
}

impl Store {
    /// In `PreFlight`: the job as it is, and no second scan.
    pub async fn start_preflight(&self, access: Access, job: Uuid) -> R<Job> {
        let (mut tx, _) = match begin(self, access, job, Action::StartPreflight).await {
            Err(StoreError::InvalidState(JobStatus::PreFlight)) => {
                return self.job(access, job).await;
            }
            begun => begun?,
        };
        is_complete(&mut tx, &*self.keys, job).await?;
        sqlx::query_file!("src/sql/start_preflight.sql", job)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query_file!("src/sql/forget_errors.sql", job)
            .execute(&mut *tx)
            .await?;
        sqlx::query_file!("src/sql/enqueue_preflight.sql", job)
            .execute(&mut *tx)
            .await?;
        ring(&mut tx, "em_work", "").await?;
        commit(tx, access, job).await
    }

    /// `preflight_no` of the job whose plan the answers are for. Another one now: `NotReady("PLAN_CHANGED")`.
    /// Order: status, plan, secrets, answers.
    pub async fn approve(
        &self,
        access: Access,
        job: Uuid,
        preflight_no: i32,
        resolutions: Vec<Resolution>,
    ) -> R<Job> {
        let (mut tx, found) = begin(self, access, job, Action::Approve).await?;
        // The ids of the issues begin at `i1` in every plan, and the scope may be another one.
        if found.preflight_no != preflight_no {
            return Err(StoreError::NotReady(PLAN_CHANGED));
        }
        if !missing(&mut tx, &*self.keys, job).await?.is_empty() {
            return Err(StoreError::NotReady(NOT_TESTED));
        }
        let (Some(to), Some(plan)) = (found.to, &found.plan) else {
            return Err(StoreError::NotReady(UNRESOLVED));
        };
        let fixes =
            check_answers(to, plan, &resolutions).map_err(|_| StoreError::NotReady(UNRESOLVED))?;
        for (mailbox, fix) in fixes {
            sqlx::query_file!(
                "src/sql/add_fix.sql",
                mailbox,
                JsonValue::from(fix.source.segments()),
                // The stored word of an action is the name of its variant.
                format!("{:?}", fix.action),
                fix.new_name
            )
            .execute(&mut *tx)
            .await?;
        }
        start(tx, access, &found, Action::Approve, found.mode).await
    }

    pub async fn pause(&self, access: Access, job: Uuid) -> R<Job> {
        let (mut tx, found) = begin(self, access, job, Action::Pause).await?;
        // No row while a cancel waits for a worker: cancel wins.
        sqlx::query_file!("src/sql/pause.sql", job)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::InvalidState(found.status))?;
        sqlx::query_file!("src/sql/hold.sql", job)
            .execute(&mut *tx)
            .await?;
        commit(tx, access, job).await
    }

    pub async fn resume(&self, access: Access, job: Uuid) -> R<Job> {
        let (mut tx, found) = begin(self, access, job, Action::Resume).await?;
        sqlx::query_file!("src/sql/resume.sql", job)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::InvalidState(found.status))?;
        sqlx::query_file!("src/sql/unhold.sql", job)
            .execute(&mut *tx)
            .await?;
        // The last mailbox may have died during the pause.
        close_job(&mut tx, job).await?;
        ring(&mut tx, "em_work", "").await?;
        commit(tx, access, job).await
    }

    pub async fn cancel(&self, access: Access, job: Uuid) -> R<Job> {
        let (mut tx, found) = begin(self, access, job, Action::Cancel).await?;
        stop(&mut tx, &found).await?;
        commit(tx, access, job).await
    }

    /// Mode `Migrate`, or `Reconcile` again when the last run was a reconcile that did not end Completed: only that mode finds mail without our key.
    pub async fn rerun(&self, access: Access, job: Uuid) -> R<Job> {
        self.run_again(access, job, Action::Rerun).await
    }

    pub async fn reconcile(&self, access: Access, job: Uuid) -> R<Job> {
        self.run_again(access, job, Action::Reconcile).await
    }

    async fn run_again(&self, access: Access, job: Uuid, action: Action) -> R<Job> {
        let (mut tx, found) = begin(self, access, job, action).await?;
        // Cancelled before the approval: nobody ever answered its issues.
        if found.status == JobStatus::Cancelled && found.run_no == 0 {
            return Err(StoreError::InvalidState(found.status));
        }
        if found.data_deleted_at.is_some() {
            return Err(StoreError::NotReady("DATA_DELETED"));
        }
        if found.status == JobStatus::Draft {
            is_complete(&mut tx, &*self.keys, job).await?;
        } else if !missing(&mut tx, &*self.keys, job).await?.is_empty() {
            return Err(StoreError::NotReady(NOT_TESTED));
        }
        let unfinished = found.mode == Mode::Reconcile && found.status != JobStatus::Completed;
        let mode = if action == Action::Reconcile || unfinished {
            Mode::Reconcile
        } else {
            Mode::Migrate
        };
        start(tx, access, &found, action, mode).await
    }
}

/// Ends a scan. Starts with `lock_job`; 04.7 completes the work item in the same transaction.
/// `false`: the scan is out of date, nothing changed. `Err` sends the job back to Draft with that code.
pub async fn finish_preflight(
    conn: &mut PgConnection,
    job: Uuid,
    preflight_no: i32,
    result: Result<&Plan, &ErrorCode>,
) -> R<bool> {
    lock(conn, job).await?;
    let version = match result {
        Ok(plan) => {
            sqlx::query_file_scalar!(
                "src/sql/finish_preflight.sql",
                job,
                preflight_no,
                Json(plan) as _
            )
            .fetch_optional(&mut *conn)
            .await?
        }
        Err(code) => {
            let code = code.as_str();
            sqlx::query_file_scalar!("src/sql/fail_preflight.sql", job, preflight_no, code)
                .fetch_optional(&mut *conn)
                .await?
        }
    };
    if version.is_none() {
        return Ok(false);
    }
    ring(conn, "em_events", &job.to_string()).await?;
    Ok(true)
}

/// How a worker stops its work on a mailbox. `GiveBack`: for a pause, a cancel or a shutdown.
#[derive(Clone, Copy, Debug)]
pub enum End<'a> {
    Done,
    Failed(&'a ErrorCode),
    /// The new mailbox refused this folder. It has the name that it was to get there.
    Refused {
        code: &'a ErrorCode,
        folder: &'a FolderPath,
    },
    GiveBack,
    Retry {
        code: &'a ErrorCode,
        wait: Duration,
    },
}

/// `Lost`: the lease was gone, nothing changed. `Ready` and `Held`: the mailbox stays open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ended {
    Lost,
    Ready,
    Held,
    Closed {
        mailbox: MailboxStatus,
        job: Option<JobStatus>,
    },
}

/// The only way a leased mailbox leaves a worker. One transaction: `lock_job`, `fence`, then what the wish of the user and `end` ask for.
pub async fn end_mailbox(store: &Store, lease: &Leased, end: End<'_>) -> R<Ended> {
    use MailboxStatus as M;
    let mut tx = store.pool().begin().await?;
    let Some((wish, _)) = lock(&mut tx, lease.job).await? else {
        return Ok(Ended::Lost);
    };
    let held = queue::fence(&mut tx, lease).await?;
    // Only an item of kind `mailbox` has one.
    let (Some(()), Some(mailbox)) = (held, lease.mailbox) else {
        return Ok(Ended::Lost);
    };
    let counts = ledger::counts(&mut tx, mailbox, lease.run_no).await?;
    let open = counts.total > counts.migrated + counts.skipped + counts.failed;

    // `close`: the end of the mailbox, unless its item goes back to the queue.
    let (given, close) = match (wish, end) {
        (Wish::Pause, _) | (Wish::Run, End::GiveBack) => {
            (queue::release(&mut tx, lease).await?, None)
        }
        (Wish::Run, End::Retry { code, wait }) => {
            let given = queue::retry_later(&mut tx, lease, code, wait).await?;
            let unreachable = if code.as_str() == KEY_SERVICE {
                KEY_SERVICE
            } else {
                "engine:unreachable"
            };
            (given, Some((M::Failed, Some(ErrorCode::new(unreachable)))))
        }
        (Wish::Run, End::Done) if open => {
            tracing::error!(%mailbox, "work ended with open messages, it is tried again");
            let gave_up = ErrorCode::new(GAVE_UP);
            let given = queue::retry_later(&mut tx, lease, &gave_up, AGAIN).await?;
            (given, Some((M::Failed, Some(gave_up))))
        }
        (_, End::Failed(code) | End::Refused { code, .. }) => {
            (None, Some((M::Failed, Some(code.clone()))))
        }
        (_, End::Done) if !open => {
            let refused = ledger::folder_error(&mut tx, mailbox).await?;
            let checked = ledger::verify_result(&mut tx, mailbox).await?;
            let whole = counts.failed == 0
                && refused.is_none()
                && checked.missing == 0
                && !checked.unchecked;
            let status = if whole { M::Completed } else { M::Partial };
            let found = if checked.missing > 0 {
                Some("engine:missing-at-destination")
            } else if checked.unchecked {
                Some("engine:not-checked")
            } else {
                checked.source_changed.then_some("engine:source-changed")
            };
            // Its folder row names it too. The mailbox alone can say that new mail came.
            let refused = refused.filter(|_| !checked.source_changed);
            (None, Some((status, refused.or(found.map(ErrorCode::new)))))
        }
        (_, End::Done | End::GiveBack | End::Retry { .. }) => (None, Some((M::Cancelled, None))),
    };
    // Before the first write to the mailbox: the lock order.
    if given.is_none() {
        queue::complete(&mut tx, lease).await?;
    }
    save_counts(&mut tx, mailbox, counts).await?;
    let ended = match (given, close) {
        (Some(Given::Ready), _) => Ended::Ready,
        (Some(Given::Held), _) => Ended::Held,
        (_, None) => Ended::Lost,
        (_, Some((status, code))) => {
            finish_mailbox(&mut tx, mailbox, status, code.as_ref()).await?;
            if let End::Refused { folder, .. } = end {
                let folder = JsonValue::from(folder.segments());
                sqlx::query_file!("src/sql/refused_folder.sql", mailbox, folder)
                    .execute(&mut *tx)
                    .await?;
            }
            let job = close_job(&mut tx, lease.job).await?;
            Ended::Closed {
                mailbox: status,
                job: job.map(|(status, _)| status),
            }
        }
    };
    ring(&mut tx, "em_events", &lease.job.to_string()).await?;
    tx.commit().await?;
    Ok(ended)
}

/// Nobody works on the mailbox any more, so it has no rate, no folder and no wait.
async fn save_counts(conn: &mut PgConnection, mailbox: Uuid, counts: Counts) -> R<()> {
    let Counts {
        total,
        migrated,
        skipped,
        failed,
    } = counts;
    sqlx::query_file!(
        "src/sql/save_progress.sql",
        mailbox,
        total,
        migrated,
        skipped,
        failed,
        0,
        None::<JsonValue>,
        None::<OffsetDateTime>
    )
    .execute(conn)
    .await?;
    Ok(())
}

async fn finish_mailbox(
    conn: &mut PgConnection,
    mailbox: Uuid,
    status: MailboxStatus,
    code: Option<&ErrorCode>,
) -> R<()> {
    // The stored word of a status is the name of its variant.
    let (status, code) = (format!("{status:?}"), code.map(ErrorCode::as_str));
    sqlx::query_file!("src/sql/finish_mailbox.sql", mailbox, status, code)
        .execute(conn)
        .await?;
    Ok(())
}

/// After `queue::bury`: closes what the dead items leave open. One transaction per item. An item with
/// an error stays for the next round and does not stop the others, unless the database is gone.
pub async fn fail_dead(store: &Store) -> R<()> {
    for dead in queue::dead_open(store.pool()).await? {
        if let Err(error) = close_dead(store, &dead).await {
            use sqlx::Error as E;
            if let StoreError::Database(E::Io(_) | E::PoolTimedOut | E::PoolClosed) = error {
                return Err(error);
            }
            let code = match &error {
                StoreError::Database(error) => error
                    .as_database_error()
                    .and_then(sqlx::error::DatabaseError::code),
                _ => None,
            };
            tracing::error!(job = %dead.job, ?code, "dead work stays open: {error}");
        }
    }
    Ok(())
}

async fn close_dead(store: &Store, dead: &Dead) -> R<()> {
    let gave_up = ErrorCode::new(GAVE_UP);
    let mut tx = store.pool().begin().await?;
    let job = lock(&mut tx, dead.job).await?;
    if dead.kind == Kind::Preflight {
        finish_preflight(&mut tx, dead.job, dead.run_no, Err(&gave_up)).await?;
    } else if let Some(mailbox) = dead.mailbox
        // The user may have started a new run since the look at the queue.
        && job.is_some_and(|(_, run_no)| run_no == dead.run_no)
    {
        let counts = ledger::counts(&mut tx, mailbox, dead.run_no).await?;
        save_counts(&mut tx, mailbox, counts).await?;
        finish_mailbox(&mut tx, mailbox, MailboxStatus::Failed, Some(&gave_up)).await?;
        close_job(&mut tx, dead.job).await?;
        ring(&mut tx, "em_events", &dead.job.to_string()).await?;
    }
    tx.commit().await?;
    Ok(())
}
