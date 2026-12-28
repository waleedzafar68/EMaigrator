//! `emaigrator run`, `resume` and `reconcile`

use emaigrator_core::{Access, Account, JobStatus, Mode, Plan, Severity, Side};
use emaigrator_engine::{Job, Resolution, StoreError};
use emaigrator_server::AppState;
use secrecy::SecretString;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Context, find, numbers,
    preflight::{LAST_WORDS, Wanted, create, delete, note_errors, run_job, scan},
    unless,
};
use crate::{
    cli::{Exit, Failure},
    output::{Checked, Console, Ended, Numbers, Outcome},
    prompt::{secret, source_secrets},
};

const WAITING: &str = "Waiting: another process works on this mailbox. If it was killed, the wait ends after 60 seconds.";

const BESIDE: &str = "Another process still works on this mailbox. If it is a server with this database, it goes on with the migration.";

pub async fn from_profile(context: Context<'_, '_>, accept_fixes: bool) -> Result<Exit, Failure> {
    let mut wanted = Wanted::read(context.options.profile.as_deref())?;
    let (settings, _telemetry) = context.settings()?;
    let secrets = wanted.secrets(context.console, &context.stop).await?;
    let (app, access) = context.migrated(settings).await?;
    let job = create(&app, access).await?;
    context.console.note(&format!("Migration {job}"));
    let approved = async {
        let (console, stop) = (&mut *context.console, &context.stop);
        let (scan_no, plan) = scan(console, &app, access, job, wanted, secrets, stop).await?;
        for line in Checked::from(&plan).text().lines() {
            context.console.note(line);
        }
        let answers = answers(&plan, accept_fixes)?;
        unless(&context.stop, approve(&app, access, job, scan_no, answers)).await
    };
    if let Err(failure) = approved.await {
        // An approval whose answer was lost has started the run: that job stays.
        if let Err(also) = delete(&app, access, job).await {
            context.console.note(&also.text);
        }
        return Err(failure);
    }
    copy(context, &app, access, job).await
}

/// Exit 4 while something needs an answer that nobody gave.
fn answers(plan: &Plan, accept_fixes: bool) -> Result<Vec<Resolution>, Failure> {
    let blocks = plan.issues.iter().filter(|issue| {
        let open = !issue.options.is_empty();
        if accept_fixes {
            issue.severity == Severity::Blocker && !open
        } else {
            issue.severity == Severity::Blocker || open
        }
    });
    let blocks = blocks.count();
    if blocks > 0 {
        let hint = if accept_fixes {
            "No recommended action solves them."
        } else {
            "Change the folders at the source, or start again with --accept-fixes to take each recommended action."
        };
        let text =
            format!("Nothing was copied: {blocks} issue(s) of the pre-flight are open. {hint}");
        return Err(Failure::new(Exit::PreflightBlocked, text));
    }
    let open = plan.issues.iter().filter(|issue| !issue.options.is_empty());
    let answers = open.map(|issue| Resolution {
        issue_id: issue.id.clone(),
        action: issue.recommended_action,
        new_name: None,
    });
    Ok(answers.collect())
}

async fn approve(
    app: &AppState,
    access: Access,
    job: Uuid,
    scan_no: i32,
    answers: Vec<Resolution>,
) -> Result<(), Failure> {
    match app.store.approve(access, job, scan_no, answers).await {
        Ok(_) => Ok(()),
        // For example a path that is too long: only a person can think of a shorter name.
        Err(StoreError::NotReady("UNRESOLVED_ISSUES")) => Err(Failure::new(
            Exit::PreflightBlocked,
            "Nothing was copied: a recommended action does not solve its issue. Change the folder at the source, or \
             use the web app to choose a name.",
        )),
        Err(error) => Err(error.into()),
    }
}

/// How a finished job starts again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Again {
    Rerun,
    Reconcile,
}

pub async fn by_id(context: Context<'_, '_>, id: Uuid, again: Again) -> Result<Exit, Failure> {
    let (settings, _telemetry) = context.settings()?;
    let (app, access) = context.migrated(settings).await?;
    let found = unless(&context.stop, find(&app.store, access, id)).await?;
    // Before a password is asked for that a setting brings back.
    let look = async { Ok(app.store.look_for_other_keys(Some(id)).await?) };
    unless(&context.stop, look).await?;
    begin(
        &context.stop.clone(),
        context.console,
        &app,
        access,
        &found,
        again,
    )
    .await?;
    copy(context, &app, access, id).await
}

/// Brings the job to `Running`, or refuses and changes nothing.
async fn begin(
    stop: &CancellationToken,
    console: &mut Console<'_>,
    app: &AppState,
    access: Access,
    found: &Job,
    again: Again,
) -> Result<(), Failure> {
    use JobStatus as S;
    let (store, id, status) = (&app.store, found.id, found.status);
    // Before a secret is asked for.
    if found.data_deleted_at.is_some() {
        return Err(StoreError::NotReady("DATA_DELETED").into());
    }
    let open = matches!(status, S::Running | S::Paused);
    if open && again == Again::Reconcile && found.mode != Mode::Reconcile {
        return Err(Failure::config(format!(
            "The migration is {status:?}. End it with emaigrator resume --id {id}, then reconcile."
        )));
    }
    match status {
        S::Running => Ok(()),
        S::Paused => {
            unless(stop, async {
                Ok(store.resume(access, id).await.map(drop)?)
            })
            .await
        }
        // Cancelled before the approval: nobody ever answered its issues.
        S::Draft | S::PreFlight | S::AwaitingApproval => {
            Err(StoreError::InvalidState(status).into())
        }
        S::Cancelled if found.run_no == 0 => Err(StoreError::InvalidState(status).into()),
        S::Completed | S::Partial | S::Failed | S::Cancelled => {
            let secrets = secrets(stop, console, app, access, id).await?;
            let started = async {
                store.renew_secrets(access, id, secrets).await?;
                match again {
                    Again::Rerun => store.rerun(access, id).await?,
                    Again::Reconcile => store.reconcile(access, id).await?,
                };
                Ok(())
            };
            unless(stop, started).await
        }
    }
}

/// What a finished job needs before it can start again. Stores nothing.
async fn secrets(
    stop: &CancellationToken,
    console: &mut Console<'_>,
    app: &AppState,
    access: Access,
    id: Uuid,
) -> Result<Vec<(Side, Option<Account>, SecretString)>, Failure> {
    let store = &app.store;
    let read = async {
        let missing = store.missing_secrets(access, id).await?;
        let view = store.view(access, id).await?;
        Ok((missing, view, store.mailboxes(access, id).await?))
    };
    let (missing, view, mailboxes) = unless(stop, read).await?;
    let source = view.connections.iter().find(|one| one.side == Side::From);
    let account = source.and_then(|source| source.spec.default_account());
    let mut sources: Vec<_> = mailboxes.into_iter().map(|one| one.source).collect();
    sources.extend(account.cloned());

    let (mut own, shared): (Vec<_>, Vec<_>) = missing
        .into_iter()
        .partition(|one| one.side == Side::From && one.auth.one_secret_per_mailbox());
    // The password of the connection also takes the place of the one that the list has for the same account.
    if own.iter().any(|one| one.mailbox.is_none()) {
        let is_account = |mailbox: &Account| {
            account.is_some_and(|own| own.as_str().eq_ignore_ascii_case(mailbox.as_str()))
        };
        own.retain(|one| !one.mailbox.as_ref().is_some_and(is_account));
    }
    let mut secrets = Vec::new();
    if let Some(first) = own.first() {
        let how = (first.provider, first.auth);
        // Without a mailbox it is the password of the connection. All or none, so that none moves to the next place.
        let of = own.iter().map(|one| one.mailbox.as_ref().or(account));
        let of: Option<Vec<_>> = of.map(Option::<&Account>::cloned).collect();
        let of = of.ok_or_else(|| Failure::config("The source connection has no account."))?;
        let found = source_secrets(console, stop, how, &sources, &of).await?;
        let each = own.into_iter().zip(found);
        secrets.extend(each.map(|(one, secret)| (one.side, one.mailbox, secret)));
    }
    for one in shared {
        let secret = secret(console, stop, one.side, one.provider, one.auth).await?;
        secrets.push((one.side, None, secret));
    }
    Ok(secrets)
}

/// Works until the job has ended, then prints its result.
async fn copy(
    context: Context<'_, '_>,
    app: &AppState,
    access: Access,
    job: Uuid,
) -> Result<Exit, Failure> {
    use JobStatus as S;
    let Context { console, stop, .. } = context;
    let ended = async {
        // Only now: this process holds nothing itself. Asked once, so of two runs that come here at the same moment
        // one waits without a word.
        let held = async { Ok(app.store.lane_is_held(access, job).await?) };
        if unless(&stop, held).await? {
            console.note(WAITING);
        }
        let status = run_job(app, job, &stop).await?;
        if status == S::Running {
            // This process has given its lease back, so it is somebody else.
            let held = timeout(LAST_WORDS, app.store.lane_is_held(access, job)).await;
            if let Ok(Ok(true)) = held {
                console.note(BESIDE);
            }
            return Err(Failure::cancelled());
        }
        numbers(&app.store, access, job).await
    };
    let ended = match ended.await {
        Ok(ended) => ended,
        Err(failure) => {
            console.note(&format!("Go on with: emaigrator resume --id {job}"));
            return Err(failure);
        }
    };
    // The mail is copied, whether or not somebody can read that here.
    if let Err(failure) = console.result(&Ended::from(ended)) {
        console.note(&failure.text);
    }
    // From here on the exit code is the one of the job, whatever else fails.
    match app.store.mailboxes(access, job).await {
        Ok(mailboxes) => note_errors(console, &mailboxes),
        Err(error) => console.note(&Failure::from(error).text),
    }
    if ended.status == S::Paused {
        console.note(&format!(
            "Somebody paused the migration. Go on with: emaigrator resume --id {job}"
        ));
    }
    Ok(exit(&ended))
}

fn exit(ended: &Numbers) -> Exit {
    match ended.status {
        JobStatus::Completed if ended.failed == 0 => Exit::Success,
        JobStatus::Completed | JobStatus::Partial | JobStatus::Paused => Exit::Partial,
        _ => Exit::Failed,
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{FolderPath, Issue, IssueType, RemediationAction};
    use emaigrator_engine::control;

    use super::{super::tests::app, *};

    fn blocked() -> Plan {
        let mut plan = Plan::default();
        plan.issues.push(Issue {
            id: "i1".into(),
            issue_type: IssueType::MessageTooLarge,
            severity: Severity::Blocker,
            mailbox_id: Uuid::nil(),
            path: FolderPath(vec!["A".into()]),
            count: Some(1),
            recommended_action: RemediationAction::SkipMessage,
            options: vec![RemediationAction::SkipMessage],
            description: "Too large.".into(),
        });
        plan
    }

    /// Today each recommended action solves its issue, so no run can come here.
    #[tokio::test]
    async fn an_answer_that_solves_nothing_exits_4() {
        let (app, access, job) = app().await;
        let mut tx = app.store.pool().begin().await.unwrap();
        let scanning = "update jobs set status = 'PreFlight', preflight_no = 1";
        sqlx::query(scanning).execute(&mut *tx).await.unwrap();
        let ended = control::finish_preflight(&mut tx, job, 1, Ok(&blocked())).await;
        assert!(ended.unwrap());
        tx.commit().await.unwrap();
        let refused = approve(&app, access, job, 1, vec![]).await.unwrap_err();
        assert_eq!(refused.exit, Exit::PreflightBlocked);
        assert!(refused.text.contains("choose a name"), "{}", refused.text);
    }

    #[test]
    fn a_run_with_a_failed_message_is_never_a_success() {
        let ended = |failed| Numbers {
            id: Uuid::nil(),
            status: JobStatus::Completed,
            migrated: 1,
            skipped: 0,
            failed,
            pending: 0,
        };
        assert_eq!(exit(&ended(0)), Exit::Success);
        assert_eq!(exit(&ended(1)), Exit::Partial);
        // Cancelled in the web app, and not with Ctrl+C.
        let status = JobStatus::Cancelled;
        assert_eq!(exit(&Numbers { status, ..ended(0) }), Exit::Failed);
    }

    /// No scan makes a blocker without an answer today, so no other test can see this rule.
    #[test]
    fn a_blocker_without_an_answer_stops_accept_fixes_too() {
        let mut plan = blocked();
        assert_eq!(answers(&plan, true).unwrap().len(), 1);
        plan.issues[0].options.clear();
        let refused = answers(&plan, true).unwrap_err();
        assert_eq!(refused.exit, Exit::PreflightBlocked);
    }
}
