//! The mail to the user who started a job, when a run of it has ended.
//!
//! Known limits:
//! - The mail can arrive more than once, always with the same Message-ID. Each of these can add one more copy: a crash
//!   or a database that is lost between the yes of the mail server and our commit, a first try whose answer never
//!   came, and each stop that drops a mail just when the server took it.
//! - After 20 attempts, about 90 minutes, the mail is given up. The results page is still right.

use std::time::Duration;

use emaigrator_core::{ErrorCode, JobStatus, ProviderId, explain};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Engine, R, within};
use crate::{
    Mail, NO_ANSWER,
    jobs::word,
    queue::{self, Given, Leased},
};

/// So long a mail that is on its way may still go on after a stop.
const AFTER_STOP: Duration = Duration::from_secs(5);

impl Engine {
    /// One claimed mail. The caller ends it with its lease.
    pub(super) async fn email(&self, lease: &Leased, stop: &CancellationToken) -> R<()> {
        let (pool, job, run) = (self.store.pool(), lease.job, lease.run_no);
        // The lease is not renewed. A slow start leaves it to the next claim, or two of them could send.
        let left = (self.timing.lease / 4).saturating_sub(lease.since.0.elapsed());
        let mail = match &self.mailer {
            Some(mailer) => within(left, self.finish_mail(job, run))
                .await?
                .map(|mail| (mailer, mail)),
            None => None,
        };
        let Some((mailer, mail)) = mail else {
            queue::complete(&mut *pool.acquire().await?, lease).await?;
            return Ok(());
        };
        let late = async {
            stop.cancelled().await;
            sleep(AFTER_STOP).await;
        };
        let sent = tokio::select! {
            biased;
            sent = mailer.send(mail) => sent,
            () = late => return self.give_back(lease).await,
        };
        if let Err(error) = sent {
            let waits = &self.timing.unit_waits;
            let before = usize::try_from(lease.attempt - 1).unwrap_or(0);
            let wait: Duration = waits[before.min(waits.len() - 1)];
            let mut conn = pool.acquire().await?;
            // It may have arrived, and a third one helps nobody.
            let given_up = if error.code.as_str() == NO_ANSWER && lease.attempt > 1 {
                queue::complete(&mut conn, lease).await?;
                true
            } else {
                let given = queue::retry_later(&mut conn, lease, &error.code, wait).await?;
                given == Some(Given::Dead)
            };
            tracing::warn!(%job, run, code = %error.code, given_up, "the mail about a run is not sent");
            return Ok(());
        }
        let Some(mut tx) = queue::fenced(pool, lease).await? else {
            tracing::warn!(%job, run, "the lease of a mail was lost while it was sent");
            return Ok(());
        };
        sqlx::query_file!("src/sql/email_sent.sql", job, run)
            .execute(&mut *tx)
            .await?;
        queue::complete(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(())
    }

    /// `None`: there is nobody to write to, or a newer run has begun and sends its own.
    async fn finish_mail(&self, job: Uuid, run: i32) -> R<Option<Mail>> {
        let facts = sqlx::query_file!("src/sql/email_facts.sql", job, run)
            .fetch_optional(self.store.pool())
            .await?;
        let Some(facts) = facts else { return Ok(None) };
        let unfit = |what: &str| sqlx::Error::Decode(format!("no {what}").into());
        let label = |provider: Option<String>, kind: Option<&str>| -> R<&'static str> {
            let provider: ProviderId = word(provider.ok_or_else(|| unfit("provider"))?)?;
            Ok(provider.label(kind == Some("workMail")))
        };
        let from = label(facts.from_provider, facts.source_kind.as_deref())?;
        let to = label(facts.to_provider, None)?;
        let changed = facts.source_changed.unwrap_or_default();
        let shared = facts.shared.unwrap_or_default();
        // The words of the page. The run went well, and something is open all the same.
        let end: JobStatus = word(facts.status)?;
        let has_copied = facts.is_empty != Some(true)
            && matches!(end, JobStatus::Completed | JobStatus::Partial);
        let (status, end) = match end {
            JobStatus::Completed if facts.is_empty == Some(true) => {
                ("Nothing was copied", "copied nothing")
            }
            JobStatus::Completed if !changed && !shared => ("Complete", "is complete"),
            JobStatus::Completed | JobStatus::Partial => {
                ("Needs your attention", "needs your attention")
            }
            JobStatus::Failed => ("Failed", "failed"),
            JobStatus::Cancelled => ("Cancelled", "was cancelled"),
            _ => return Err(unfit("end of a run").into()),
        };
        let [copied, already, failed] =
            [facts.migrated, facts.skipped, facts.failed].map(Option::unwrap_or_default);
        let compare = facts.to_compare.unwrap_or_default();
        let failed = (failed - compare).max(0);
        let failed_label = if facts.is_mixed == Some(true) && failed > 0 {
            "Failed or to compare"
        } else {
            "Failed"
        };
        let compare = match compare {
            0 => String::new(),
            some => format!("To compare by hand: {some}\n"),
        };
        let url = &self.public_url;
        let unfinished = match (facts.unfinished, facts.mailboxes) {
            (Some(some @ 1..), Some(all)) => format!("Mailboxes not finished: {some} of {all}\n"),
            _ => String::new(),
        };
        let changed = changed.then(|| explain(&ErrorCode::new("engine:source-changed")));
        let is_deleted = facts.is_deleted.unwrap_or_default();
        let changed = changed.flatten().map_or_else(String::new, |rule| {
            // Without the records it never runs again, and has no report.
            let next = if is_deleted {
                "The records of this migration were deleted, so it cannot run again. Start a new migration to copy the new mail."
            } else {
                rule.suggestion
            };
            let text = format!("{} {next}\n", rule.diagnosis);
            if facts.mailboxes > Some(1) {
                text.replacen("The old mailbox", "At least one old mailbox", 1)
            } else {
                text
            }
        });
        let shared = if shared && has_copied {
            "More than one old mailbox went into the same new one. Compare by hand the mail that more than one of them had. The results page says how.\n"
        } else {
            ""
        };
        let results = if is_deleted {
            "Results"
        } else {
            "Results and report"
        };
        Ok(Some(Mail {
            id: format!("{job}.{run}"),
            to: word(facts.email)?,
            subject: format!("Your {from} → {to} migration {end}"),
            text: format!(
                "Your migration from {from} to {to} {end}.\n\n\
                 Status: {status}\n{unfinished}Copied: {copied}\nAlready there: {already}\n{failed_label}: {failed}\n{compare}{changed}{shared}\n\
                 {results}: {url}/migrations/{job}/results\n"
            ),
        }))
    }
}
