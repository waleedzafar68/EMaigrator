//! The mail to the user who started a job, when a run of it has ended.
//!
//! Known limits:
//! - A crash, or a database that is lost, between the yes of the mail server and our commit sends the mail twice.
//! - After 20 attempts, about 90 minutes, the mail is given up. The results page is still right.

use std::time::Duration;

use emaigrator_core::{JobStatus, ProviderId};
use uuid::Uuid;

use super::{Engine, R, within};
use crate::{
    Mail,
    jobs::word,
    queue::{self, Given, Leased},
};

impl Engine {
    /// One claimed mail. The caller ends it with its lease.
    pub(super) async fn email(&self, lease: &Leased) -> R<()> {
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
        if let Err(error) = mailer.send(mail).await {
            let waits = &self.timing.unit_waits;
            let before = usize::try_from(lease.attempt - 1).unwrap_or(0);
            let wait: Duration = waits[before.min(waits.len() - 1)];
            let mut conn = pool.acquire().await?;
            let given = queue::retry_later(&mut conn, lease, &error.code, wait).await?;
            let given_up = given == Some(Given::Dead);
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
        let label = |provider: Option<String>| -> R<&'static str> {
            Ok(match word(provider.ok_or_else(|| unfit("provider"))?)? {
                ProviderId::Imap if facts.source_kind.as_deref() == Some("workMail") => "WorkMail",
                ProviderId::Imap => "IMAP",
                ProviderId::Graph => "Microsoft 365",
                ProviderId::Gmail => "Google",
            })
        };
        let (from, to) = (label(facts.from_provider)?, label(facts.to_provider)?);
        let (status, end) = match word(facts.status)? {
            JobStatus::Completed => ("Completed", "is complete"),
            JobStatus::Partial => ("Partly done", "needs your decision"),
            JobStatus::Failed => ("Failed", "failed"),
            JobStatus::Cancelled => ("Cancelled", "was cancelled"),
            _ => return Err(unfit("end of a run").into()),
        };
        let [copied, already, failed] =
            [facts.migrated, facts.skipped, facts.failed].map(Option::unwrap_or_default);
        let url = &self.public_url;
        Ok(Some(Mail {
            to: word(facts.email)?,
            subject: format!("Your {from} → {to} migration {end}"),
            text: format!(
                "Your migration from {from} to {to} has ended.\n\n\
                 Status: {status}\nCopied: {copied}\nAlready there: {already}\nFailed: {failed}\n\n\
                 Results and report: {url}/migrations/{job}/results\n"
            ),
        }))
    }
}
