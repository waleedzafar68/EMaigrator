//! `emaigrator run`, `resume` and `reconcile`

use emaigrator_core::{Access, JobStatus, Mode, Plan, Severity};
use emaigrator_engine::{Job, Resolution, StoreError};
use emaigrator_server::AppState;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Context, find, numbers,
    preflight::{Wanted, create, delete, run_job, scan},
    unless,
};
use crate::{
    cli::{Exit, Failure},
    output::{Checked, Console, Ended, Outcome, explained},
    prompt::secret,
};

const WAITING: &str = "Waiting: another process works on this mailbox. If it was killed, the wait ends after 60 seconds.";

pub async fn from_profile(context: Context<'_, '_>, accept_fixes: bool) -> Result<Exit, Failure> {
    let wanted = Wanted::read(context.options.profile.as_deref())?;
    let (settings, _telemetry) = context.settings()?;
    let secrets = wanted.secrets(context.console, &context.stop).await?;
    let (app, access) = context.migrated(settings).await?;
    let job = create(&app, access).await?;
    context.console.note(&format!("Migration {job}"));
    let approved = async {
        let plan = scan(&app, access, job, wanted, secrets, &context.stop).await?;
        context.console.note(&Checked::from(&plan).text());
        let answers = answers(&plan, accept_fixes)?;
        unless(&context.stop, approve(&app, access, job, answers)).await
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
    answers: Vec<Resolution>,
) -> Result<(), Failure> {
    match app.store.approve(access, job, answers).await {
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
            let missing = async { Ok(store.missing_secrets(access, id).await?) };
            let missing = unless(stop, missing).await?;
            // 08.1 reads the passwords of a batch.
            if let Some(mailbox) = missing.iter().find_map(|entry| entry.mailbox.as_ref()) {
                return Err(Failure::config(format!(
                    "The password of {} is needed. Enter it in the web app.",
                    mailbox.as_str()
                )));
            }
            let mut secrets = Vec::new();
            for entry in missing {
                let secret = secret(console, stop, entry.side, entry.provider, entry.auth).await?;
                secrets.push((entry.side, secret));
            }
            let started = async {
                for (side, secret) in secrets {
                    store.renew_secret(access, id, side, None, secret).await?;
                }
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
        // Only now: this process holds nothing itself.
        let held = async { Ok(app.store.lane_is_held(access, job).await?) };
        if unless(&stop, held).await? {
            console.note(WAITING);
        }
        let status = run_job(app, job, &stop).await?;
        if status == S::Running {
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
    console.result(&Ended::from(ended))?;
    for mailbox in app.store.mailboxes(access, job).await? {
        if let Some(code) = &mailbox.error_code {
            console.note(&format!("{}: {}", mailbox.source.as_str(), explained(code)));
        }
    }
    Ok(match ended.status {
        S::Completed if ended.failed == 0 => Exit::Success,
        S::Completed | S::Partial => Exit::Partial,
        S::Paused => {
            console.note(&format!(
                "Somebody paused the migration. Go on with: emaigrator resume --id {job}"
            ));
            Exit::Partial
        }
        _ => Exit::Failed,
    })
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{FolderPath, Issue, IssueType, RemediationAction};

    use super::*;

    /// No scan makes a blocker without an answer today, so no other test can see this rule.
    #[test]
    fn a_blocker_without_an_answer_stops_accept_fixes_too() {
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
        assert_eq!(answers(&plan, true).unwrap().len(), 1);
        plan.issues[0].options.clear();
        let refused = answers(&plan, true).unwrap_err();
        assert_eq!(refused.exit, Exit::PreflightBlocked);
    }
}
