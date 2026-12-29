//! Every JSON body and event of the API. `openapi.json` comes from these types, so a change here changes the web app.
//!
//! - `T | null` on the wire: `Option<T>` with `schema(required)`.
//! - A field that may be left out: `skip_serializing_if`, and `schema(nullable = false)` when it is never `null`.
//! - What a caller sends has `deny_unknown_fields`: a misspelled `excludeFolders` must not copy mail that somebody left out.
//! - A secret is a `SecretString`, and no type here has a `Debug`.

use std::collections::BTreeMap;

use emaigrator_connectors::{ConnectionSpec, ImapTls, ProviderInfo};
use emaigrator_core::{
    AuthMethod, ErrorCode, Estimate, FolderPath, Issue, JobStatus, MailboxStatus, Mode, ProviderId,
    RemediationAction, Side, explain, while_waiting, whose,
};
use emaigrator_engine::{AuditRow, ConnectionInfo, JobView, Mailbox};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, serde::rfc3339};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::Code;

#[derive(Serialize, ToSchema)]
pub struct Health {
    pub status: &'static str,
}

/// Every answer that is not 2xx.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorBody {
    pub code: Code,
    pub message: String,
    /// Also in the header `X-Trace-Id`, and in the log.
    pub trace_id: String,
    /// Only with `VALIDATION_FAILED`, `INVALID_CSV` and `UNRESOLVED_ISSUES`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Vec<String>>,
    /// Only with `INVALID_STATE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub status: Option<JobStatus>,
}

/// What a mail server's refusal means.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Explained {
    /// A public code of the error catalogue, or `UNKNOWN_ERROR`.
    pub code: String,
    /// The sanitised signature, for example `graph:403:ErrorAccessDenied`.
    pub detail: String,
    pub diagnosis: String,
    pub suggestion: String,
    #[schema(required)]
    pub help_url: Option<String>,
}

// People

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegisterRequest {
    #[schema(value_type = String)]
    pub code: SecretString,
    pub email: String,
    #[schema(value_type = String)]
    pub password: SecretString,
    #[schema(nullable = false)]
    pub organization_name: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    pub email: String,
    #[schema(value_type = String)]
    pub password: SecretString,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Me {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub email: String,
    pub is_admin: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InviteRequest {
    pub email: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InviteResponse {
    pub link: String,
    #[serde(with = "rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub id: Uuid,
    pub email: String,
    pub is_admin: bool,
    #[serde(with = "rfc3339")]
    pub created_at: OffsetDateTime,
}

/// The oldest account first, 500 at most.
#[derive(Serialize, ToSchema)]
pub struct People {
    pub people: Vec<Person>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetAdminRequest {
    pub is_admin: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResetRequest {
    pub email: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResetConfirm {
    #[schema(value_type = String)]
    pub code: SecretString,
    #[schema(value_type = String)]
    pub password: SecretString,
}

// Jobs

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapability {
    pub id: ProviderId,
    pub can_be_source: bool,
    pub can_be_destination: bool,
    pub can_batch: bool,
    pub supported_auth: Vec<AuthMethod>,
}

#[derive(Clone, Copy, Serialize, ToSchema)]
pub struct Counts {
    pub total: i64,
    pub migrated: i64,
    pub skipped: i64,
    pub failed: i64,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MailboxProgress {
    pub id: Uuid,
    pub source: String,
    pub dest: String,
    pub status: MailboxStatus,
    #[serde(flatten)]
    pub counts: Counts,
    #[schema(required)]
    pub current_folder: Option<FolderPath>,
    pub msg_per_min: i64,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub throttled_until: Option<OffsetDateTime>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub started_at: Option<OffsetDateTime>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub finished_at: Option<OffsetDateTime>,
    #[schema(required)]
    pub error: Option<Explained>,
    /// A password of its own that can be used. Only in the list of the mailboxes, not in events.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub has_secret: Option<bool>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileProgress {
    pub folders_done: i64,
    pub folder_total: i64,
    pub copied: i64,
    pub backfilled: i64,
    pub skipped: i64,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    #[serde(flatten)]
    pub counts: Counts,
    /// floor((migrated + skipped + failed) * 1000 / total) / 10, and 0 when total is 0.
    pub percent: f64,
    pub msg_per_min: i64,
    pub throttled: bool,
    /// Only in mode `reconcile`.
    #[schema(required)]
    pub reconcile: Option<ReconcileProgress>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionView {
    pub provider: ProviderId,
    pub auth: AuthMethod,
    /// Never a secret.
    pub settings: BTreeMap<String, String>,
    pub has_secret: bool,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub tested_at: Option<OffsetDateTime>,
    #[schema(required)]
    pub test_ok: Option<bool>,
    #[schema(required)]
    pub test_error: Option<Explained>,
}

#[derive(Serialize, ToSchema)]
pub struct Connections {
    #[schema(required)]
    pub from: Option<ConnectionView>,
    #[schema(required)]
    pub to: Option<ConnectionView>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Migration {
    pub id: Uuid,
    pub status: JobStatus,
    pub mode: Mode,
    pub wizard_step: i32,
    #[schema(required)]
    pub from: Option<ProviderId>,
    #[schema(required)]
    pub to: Option<ProviderId>,
    pub is_batch: bool,
    pub mailbox_count: i64,
    pub include_folders: Vec<FolderPath>,
    pub exclude_folders: Vec<FolderPath>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub since: Option<OffsetDateTime>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub before: Option<OffsetDateTime>,
    pub store_subjects: bool,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub keep_secrets_until: Option<OffsetDateTime>,
    pub connections: Connections,
    #[schema(required)]
    pub progress: Option<Progress>,
    #[schema(required)]
    pub error: Option<Explained>,
    #[serde(with = "rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub started_at: Option<OffsetDateTime>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub finished_at: Option<OffsetDateTime>,
    /// Not `null`: no re-run, no reconcile.
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub data_deleted_at: Option<OffsetDateTime>,
    /// The user has cancelled a run, and the mail in progress still ends. The status stays Running or Paused until then.
    pub cancelling: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetEndpointsRequest {
    pub from: ProviderId,
    pub to: ProviderId,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetModeRequest {
    pub mode: Mode,
}

/// Keys of `settings`: `preset` (`workmail` or `custom`), `region`, `host`, `port`, `security`, `tenantId`, `clientId`, `accountEmail`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionRequest {
    pub auth: AuthMethod,
    pub settings: BTreeMap<String, String>,
    #[schema(value_type = Option<String>, nullable = false)]
    pub secret: Option<SecretString>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestResult {
    pub ok: bool,
    pub folder_count: u64,
    /// `null`: not all was counted in time. The page then says "at least" before `folderCount`.
    #[schema(required)]
    pub message_count: Option<u64>,
    #[schema(required)]
    pub error: Option<Explained>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MailboxPair {
    pub source_mailbox: String,
    pub dest_mailbox: String,
    #[schema(value_type = Option<String>, nullable = false)]
    pub source_secret: Option<SecretString>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceConnection {
    pub auth: AuthMethod,
    pub settings: BTreeMap<String, String>,
}

#[derive(Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScopeRequest {
    pub is_batch: bool,
    pub pairs: Vec<MailboxPair>,
    #[serde(default)]
    pub include_folders: Vec<FolderPath>,
    #[serde(default)]
    pub exclude_folders: Vec<FolderPath>,
    #[serde(default, with = "rfc3339::option")]
    pub since: Option<OffsetDateTime>,
    #[serde(default, with = "rfc3339::option")]
    pub before: Option<OffsetDateTime>,
    #[serde(default)]
    pub store_subjects: bool,
    #[serde(default, with = "rfc3339::option")]
    pub keep_secrets_until: Option<OffsetDateTime>,
    /// `connections.from` as the page showed it when the passwords were typed. Needed with a `sourceSecret`.
    #[schema(nullable = false)]
    pub source_connection: Option<SourceConnection>,
}

/// `PUT scope` as a form. A file always makes a batch.
#[derive(ToSchema)]
#[expect(
    dead_code,
    reason = "for the document, the form is read piece by piece"
)]
pub struct ScopeForm {
    /// CSV with the columns `source_mailbox`, `destination_mailbox`, and `source_password` where each source mailbox
    /// has its own. At most 5 MiB.
    #[schema(value_type = String, content_media_type = "text/csv")]
    file: Vec<u8>,
    /// Its `pairs` mean nothing here.
    #[schema(nullable = false)]
    scope: Option<ScopeRequest>,
}

// Pre-flight

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreflightPlan {
    pub scanning: bool,
    pub scan_no: i32,
    pub issues: Vec<Issue>,
    pub estimate: Estimate,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssueAnswer {
    pub issue_id: String,
    pub action: RemediationAction,
    #[schema(nullable = false)]
    pub new_name: Option<String>,
}

/// `scanNo` of the plan that the page shows, or 409 `PLAN_CHANGED`. One entry for every issue whose `options` is
/// not empty, or 409 `UNRESOLVED_ISSUES`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApproveRequest {
    pub scan_no: i32,
    pub resolutions: Vec<IssueAnswer>,
}

// Results

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FolderResult {
    pub mailbox_id: Uuid,
    pub source: FolderPath,
    pub dest: FolderPath,
    #[serde(flatten)]
    pub counts: Counts,
    /// Of `failed`: the copy is there or may be there, and a person has to compare.
    pub to_compare: i64,
    /// The three are `null` until the folder is verified.
    #[schema(required)]
    pub source_count: Option<i64>,
    #[schema(required)]
    pub dest_found: Option<i64>,
    #[schema(required)]
    pub dest_missing: Option<i64>,
    /// The source refused to list this folder, so its mail is not copied.
    #[schema(required)]
    pub error: Option<Explained>,
}

#[derive(Serialize, ToSchema)]
pub struct Failures {
    pub error: Explained,
    pub count: i64,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Results {
    pub status: JobStatus,
    pub counts: Counts,
    pub folders: Vec<FolderResult>,
    /// `null` until every folder is verified. Show a tick only for `true`.
    #[schema(required)]
    pub matched: Option<bool>,
    /// The oldest moment at which a folder was compared in this run. Mail that came later is not in the answer. `null` when no
    /// folder was compared.
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub checked_at: Option<OffsetDateTime>,
    pub failures: Vec<Failures>,
    /// Of messages that arrived, with a change worth knowing. They are no failures.
    pub notes: Vec<Failures>,
    #[schema(required)]
    pub duration_seconds: Option<i64>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub log_deletes_at: Option<OffsetDateTime>,
    /// `true` when `[ai]` is set.
    pub ai_help: bool,
}

/// `detail` of an `Explained` whose code is `UNKNOWN_ERROR` or one of the three general refusals: `GRAPH_REQUEST_REFUSED`,
/// `GMAIL_REQUEST_REFUSED`, `IMAP_COMMAND_REFUSED`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExplainRequest {
    pub code: String,
}

/// A guess of the model. `ok` false: no usable answer.
#[derive(Serialize, ToSchema)]
pub struct AiExplanation {
    pub ok: bool,
    #[schema(required)]
    pub cause: Option<String>,
    #[schema(required)]
    pub advice: Option<String>,
    pub model: String,
}

#[derive(Serialize, ToSchema)]
pub enum LedgerStatus {
    Pending,
    Writing,
    Migrated,
    Skipped,
    Failed,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: String,
    pub mailbox_id: Uuid,
    #[schema(required)]
    pub subject: Option<String>,
    #[schema(required)]
    pub message_id: Option<String>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub date: Option<OffsetDateTime>,
    pub source_folder: FolderPath,
    pub dest_folder: FolderPath,
    #[schema(value_type = LedgerStatus)]
    pub status: &'static str,
    #[schema(required)]
    pub size_bytes: Option<i64>,
    #[schema(required)]
    pub error: Option<Explained>,
}

/// Lists: `?after=<nextAfter>&limit=<1..500>`.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PageOf<T> {
    pub items: Vec<T>,
    #[schema(required)]
    pub next_after: Option<String>,
}

// GET /api/v1/events

/// The name of each event, and its data.
#[derive(Serialize, ToSchema)]
pub struct StreamEvents {
    pub snapshot: Snapshot,
    pub progress: ProgressEvent,
    pub status: StatusEvent,
    pub preflight: PreflightEvent,
    #[serde(rename = "session-expired")]
    pub session_expired: SessionExpired,
}

#[derive(Serialize, ToSchema)]
pub struct Snapshot {
    pub migrations: Vec<SnapshotMigration>,
}

#[derive(Serialize, ToSchema)]
pub struct SnapshotMigration {
    pub id: Uuid,
    pub status: JobStatus,
    pub mode: Mode,
    pub cancelling: bool,
    pub progress: Progress,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub migration_id: Uuid,
    pub mode: Mode,
    pub cancelling: bool,
    pub progress: Progress,
    #[schema(required)]
    pub mailbox: Option<MailboxProgress>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StatusEvent {
    pub migration_id: Uuid,
    pub status: JobStatus,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreflightEvent {
    pub migration_id: Uuid,
    pub state: PreflightEnd,
    #[schema(required)]
    pub error: Option<Explained>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum PreflightEnd {
    Done,
    Failed,
}

#[derive(Serialize, ToSchema)]
pub struct SessionExpired {}

// What the engine gives, as the API shows it

impl From<&ProviderInfo> for ProviderCapability {
    fn from(info: &ProviderInfo) -> Self {
        Self {
            id: info.id,
            can_be_source: info.can_be_source,
            can_be_destination: info.can_be_destination,
            can_batch: info.can_batch,
            supported_auth: info.supported_auth.to_vec(),
        }
    }
}

impl From<emaigrator_engine::Counts> for Counts {
    fn from(counts: emaigrator_engine::Counts) -> Self {
        Self {
            total: counts.total.into(),
            migrated: counts.migrated.into(),
            skipped: counts.skipped.into(),
            failed: counts.failed.into(),
        }
    }
}

pub fn progress(view: &JobView) -> Progress {
    let counts = Counts::from(view.counts);
    let done = counts.migrated + counts.skipped + counts.failed;
    // Rounded down, so that 100 means that nothing is open.
    let tenths = (done * 1000).checked_div(counts.total).unwrap_or(0);
    let reconcile = ReconcileProgress {
        folders_done: view.folders_done,
        folder_total: view.folders_total,
        copied: counts.migrated,
        backfilled: view.backfilled,
        // A repaired message is in both. The folder can know of it a moment before the mailbox does.
        skipped: (counts.skipped - view.backfilled).max(0),
    };
    Progress {
        counts,
        percent: f64::from(u16::try_from(tenths).unwrap_or(1000)) / 10.0,
        msg_per_min: view.msgs_per_min,
        throttled: view.throttled,
        // "Delete my data" took the folders, and with them these numbers.
        reconcile: (view.job.mode == Mode::Reconcile && view.job.data_deleted_at.is_none())
            .then_some(reconcile),
    }
}

pub fn explained(code: &ErrorCode) -> Explained {
    let rule = explain(code);
    let text = |known: Option<&str>, other: &str| known.unwrap_or(other).to_owned();
    Explained {
        code: text(rule.map(|rule| rule.public_code), "UNKNOWN_ERROR"),
        detail: code.as_str().to_owned(),
        diagnosis: whose(code).to_owned()
            + rule.map_or("An error that this program does not know.", |rule| {
                rule.diagnosis
            }),
        suggestion: text(
            rule.map(|rule| rule.suggestion),
            "Try again. If it happens again, report the problem with this code.",
        ),
        help_url: rule
            .and_then(|rule| rule.help)
            .map(|path| format!("https://emaigrator.com{path}")),
    }
}

pub fn mailbox(row: &Mailbox) -> MailboxProgress {
    let mut error = row.error_code.as_ref().map(explained);
    if let Some(error) = &mut error
        && matches!(row.status, MailboxStatus::Pending | MailboxStatus::Running)
    {
        error.suggestion = while_waiting(&error.suggestion);
    }
    MailboxProgress {
        id: row.id,
        source: row.source.as_str().to_owned(),
        dest: row.dest.as_str().to_owned(),
        status: row.status,
        counts: row.counts.into(),
        current_folder: row.current_folder.clone(),
        msg_per_min: row.msgs_per_min.into(),
        throttled_until: row.throttled_until,
        started_at: row.started_at,
        finished_at: row.finished_at,
        error,
        has_secret: None,
    }
}

impl From<emaigrator_engine::FolderResult> for FolderResult {
    fn from(row: emaigrator_engine::FolderResult) -> Self {
        Self {
            mailbox_id: row.mailbox,
            source: row.source,
            dest: row.dest,
            counts: row.counts.into(),
            to_compare: row.to_compare.into(),
            source_count: row.source_count.map(Into::into),
            dest_found: row.dest_found.map(Into::into),
            dest_missing: row.dest_missing.map(Into::into),
            error: row.error.as_ref().map(explained),
        }
    }
}

impl From<AuditRow> for AuditEntry {
    fn from(row: AuditRow) -> Self {
        Self {
            id: row.id.to_string(),
            mailbox_id: row.mailbox,
            subject: row.subject,
            message_id: row.message_id,
            // RFC 3339 cannot write other years, and one such message must not hide its whole page.
            date: row.date.filter(|date| (0..=9999).contains(&date.year())),
            source_folder: row.source,
            dest_folder: row.dest,
            status: row.status,
            size_bytes: row.size,
            error: row.error_code.as_ref().map(explained),
        }
    }
}

/// `ConnectionSpec::parse` turns it back into the same spec.
pub fn settings(spec: &ConnectionSpec) -> BTreeMap<String, String> {
    let own = match spec {
        ConnectionSpec::WorkMail { region, .. } => {
            vec![
                ("preset", "workmail".to_owned()),
                ("region", region.clone()),
            ]
        }
        ConnectionSpec::Imap {
            host, port, tls, ..
        } => {
            let security = match tls {
                ImapTls::Implicit => "implicit",
                ImapTls::StartTls => "starttls",
            };
            vec![
                ("preset", "custom".to_owned()),
                ("host", host.clone()),
                ("port", port.to_string()),
                ("security", security.to_owned()),
            ]
        }
        ConnectionSpec::Graph {
            tenant_id,
            client_id,
            ..
        } => vec![
            ("tenantId", tenant_id.clone()),
            ("clientId", client_id.clone()),
        ],
        ConnectionSpec::Gmail { .. } => vec![],
    };
    let account = spec.default_account();
    let account = account.map(|account| ("accountEmail", account.as_str().to_owned()));
    let all = own.into_iter().chain(account);
    all.map(|(key, value)| (key.to_owned(), value)).collect()
}

impl From<&ConnectionInfo> for ConnectionView {
    fn from(info: &ConnectionInfo) -> Self {
        Self {
            provider: info.spec.provider(),
            auth: info.auth,
            settings: settings(&info.spec),
            has_secret: info.has_secret,
            tested_at: info.tested_at,
            test_ok: info.test_ok,
            test_error: info.test_code.as_ref().map(explained),
        }
    }
}

impl From<JobView> for Migration {
    fn from(view: JobView) -> Self {
        let side = |side: Side| {
            let mut all = view.connections.iter();
            all.find(|info| info.side == side).map(Into::into)
        };
        let connections = Connections {
            from: side(Side::From),
            to: side(Side::To),
        };
        let progress = (view.mailbox_count > 0).then(|| progress(&view));
        let job = view.job;
        Self {
            id: job.id,
            status: job.status,
            mode: job.mode,
            wizard_step: job.wizard_step,
            from: job.from,
            to: job.to,
            is_batch: job.is_batch,
            mailbox_count: view.mailbox_count,
            include_folders: job.include,
            exclude_folders: job.exclude,
            since: job.since,
            before: job.before,
            store_subjects: job.store_subjects,
            keep_secrets_until: job.keep_secrets_until,
            connections,
            progress,
            error: job.error_code.as_ref().map(explained),
            created_at: job.created_at,
            started_at: job.started_at,
            finished_at: job.finished_at,
            data_deleted_at: job.data_deleted_at,
            cancelling: job.cancelling,
        }
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{Account, TenantId};
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json, to_value};
    use time::macros::datetime;

    use super::*;

    const COUNTS: Counts = Counts {
        total: 4,
        migrated: 1,
        skipped: 1,
        failed: 0,
    };

    fn some_progress() -> Progress {
        Progress {
            counts: COUNTS,
            percent: 50.0,
            msg_per_min: 0,
            throttled: false,
            reconcile: None,
        }
    }

    fn is_strict<T: DeserializeOwned>(good: Value) {
        assert!(T::deserialize(&good).is_ok(), "{good}");
        let mut more = good;
        more["excludeFoldesr"] = json!([]);
        assert!(T::deserialize(&more).is_err(), "{more}");
    }

    #[test]
    fn a_request_with_an_unknown_field_is_refused() {
        let connection = json!({ "auth": "ImapBasic", "settings": {} });
        let pair = json!({ "sourceMailbox": "a", "destMailbox": "b" });
        let answer = json!({ "issueId": "i1", "action": "None" });
        is_strict::<RegisterRequest>(json!({ "code": "c", "email": "e", "password": "p" }));
        is_strict::<LoginRequest>(json!({ "email": "e", "password": "p" }));
        is_strict::<InviteRequest>(json!({ "email": "e" }));
        is_strict::<SetAdminRequest>(json!({ "isAdmin": true }));
        is_strict::<ResetRequest>(json!({ "email": "e" }));
        is_strict::<ResetConfirm>(json!({ "code": "c", "password": "p" }));
        is_strict::<SetEndpointsRequest>(json!({ "from": "imap", "to": "graph" }));
        is_strict::<SetModeRequest>(json!({ "mode": "migrate" }));
        is_strict::<ConnectionRequest>(connection.clone());
        is_strict::<MailboxPair>(pair.clone());
        is_strict::<SourceConnection>(connection.clone());
        is_strict::<ScopeRequest>(
            json!({ "isBatch": true, "pairs": [pair], "sourceConnection": connection }),
        );
        is_strict::<IssueAnswer>(answer.clone());
        is_strict::<ApproveRequest>(json!({ "scanNo": 1, "resolutions": [answer] }));
        is_strict::<ExplainRequest>(json!({ "code": "c" }));
        // A new type needs a line above.
        let types = include_str!("wire.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let derives = types.split("#[derive(").skip(1);
        let types = derives.filter(|rest| rest.split(")]").next().unwrap().contains("Deserialize"));
        assert_eq!(types.count(), 15);
    }

    /// Follows one name of the document through `$ref` and `allOf`. The required names, and all names.
    fn names(document: &Value, schema: &Value) -> (Vec<String>, Vec<String>) {
        if let Some(name) = schema["$ref"].as_str() {
            return names(
                document,
                &document["components"]["schemas"][name.rsplit('/').next().unwrap()],
            );
        }
        let own = schema["required"].as_array().into_iter().flatten();
        let mut required: Vec<_> = own.map(|name| name.as_str().unwrap().to_owned()).collect();
        let mut all: Vec<_> = schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, _)| name.clone())
            .collect();
        for part in schema["allOf"].as_array().into_iter().flatten() {
            let (more_required, more) = names(document, part);
            required.extend(more_required);
            all.extend(more);
        }
        required.sort();
        all.sort();
        (required, all)
    }

    #[test]
    fn a_mailbox_that_waits_is_not_told_to_run_again() {
        let mut row = crate::report::sample::mailbox(1, "a@old.com", "a@new.com");
        row.error_code = Some(ErrorCode::new("graph:507"));
        let mut advice = |status| {
            row.status = status;
            mailbox(&row).error.unwrap().suggestion
        };
        let rest = " Mail that has arrived is not copied twice.";
        let whole = format!("Free space or assign a larger plan, then run again.{rest}");
        let short = format!("Free space or assign a larger plan.{rest}");
        assert_eq!(advice(MailboxStatus::Failed), whole);
        assert_eq!(advice(MailboxStatus::Pending), short);
        assert_eq!(advice(MailboxStatus::Running), short);
    }

    /// The document says which fields are there. With nothing to tell, `serde` must send the same ones as `null`.
    #[test]
    #[expect(clippy::too_many_lines, reason = "one sample of each type")]
    fn an_answer_has_every_field_that_the_document_promises() {
        let document: Value = serde_json::from_str(&crate::openapi_json()).unwrap();
        let (id, at) = (Uuid::nil(), datetime!(2027-01-31 08:00 UTC));
        let path = || FolderPath(vec!["Inbox".to_owned()]);
        let explained = || Explained {
            code: String::new(),
            detail: String::new(),
            diagnosis: String::new(),
            suggestion: String::new(),
            help_url: None,
        };
        let mailbox = MailboxProgress {
            id,
            source: String::new(),
            dest: String::new(),
            status: MailboxStatus::Pending,
            counts: COUNTS,
            current_folder: None,
            msg_per_min: 0,
            throttled_until: None,
            started_at: None,
            finished_at: None,
            error: None,
            has_secret: None,
        };
        let connection = ConnectionView {
            provider: ProviderId::Imap,
            auth: AuthMethod::ImapBasic,
            settings: BTreeMap::new(),
            has_secret: false,
            tested_at: None,
            test_ok: None,
            test_error: None,
        };
        let migration = Migration {
            id,
            status: JobStatus::Draft,
            mode: Mode::Migrate,
            wizard_step: 1,
            from: None,
            to: None,
            is_batch: false,
            mailbox_count: 0,
            include_folders: vec![],
            exclude_folders: vec![],
            since: None,
            before: None,
            store_subjects: false,
            keep_secrets_until: None,
            connections: Connections {
                from: None,
                to: None,
            },
            progress: None,
            error: None,
            created_at: at,
            started_at: None,
            finished_at: None,
            data_deleted_at: None,
            cancelling: false,
        };
        let folder = FolderResult {
            mailbox_id: id,
            source: path(),
            dest: path(),
            counts: COUNTS,
            to_compare: 0,
            source_count: None,
            dest_found: None,
            dest_missing: None,
            error: None,
        };
        let results = Results {
            status: JobStatus::Completed,
            counts: COUNTS,
            folders: vec![],
            matched: None,
            checked_at: None,
            failures: vec![],
            notes: vec![],
            duration_seconds: None,
            log_deletes_at: None,
            ai_help: false,
        };
        let explanation = AiExplanation {
            ok: false,
            cause: None,
            advice: None,
            model: String::new(),
        };
        let audit = AuditEntry {
            id: "1".to_owned(),
            mailbox_id: id,
            subject: None,
            message_id: None,
            date: None,
            source_folder: path(),
            dest_folder: path(),
            status: "Migrated",
            size_bytes: None,
            error: None,
        };
        let tested = ConnectionTestResult {
            ok: true,
            folder_count: 1,
            message_count: None,
            error: None,
        };
        let event = ProgressEvent {
            migration_id: id,
            mode: Mode::Migrate,
            cancelling: false,
            progress: some_progress(),
            mailbox: None,
        };
        let preflight = PreflightEvent {
            migration_id: id,
            state: PreflightEnd::Done,
            error: None,
        };
        let body = ApiErrorBody {
            code: Code::NotFound,
            message: String::new(),
            trace_id: String::new(),
            fields: BTreeMap::new(),
            status: None,
        };
        let page = PageOf {
            items: vec![to_value(&migration).unwrap()],
            next_after: None,
        };
        for (name, sent, left_out) in [
            ("ApiErrorBody", to_value(body), 2),
            ("Explained", to_value(explained()), 0),
            ("MailboxProgress", to_value(mailbox), 1),
            ("Progress", to_value(some_progress()), 0),
            ("ConnectionView", to_value(connection), 0),
            ("Connections", to_value(&migration.connections), 0),
            ("Migration", to_value(&migration), 0),
            ("PageOf_Migration", to_value(page), 0),
            ("FolderResult", to_value(folder), 0),
            ("Results", to_value(results), 0),
            ("AiExplanation", to_value(explanation), 0),
            ("AuditEntry", to_value(audit), 0),
            ("ConnectionTestResult", to_value(tested), 0),
            ("ProgressEvent", to_value(event), 0),
            ("PreflightEvent", to_value(preflight), 0),
        ] {
            let sent = sent.unwrap();
            let mut sent: Vec<_> = sent.as_object().unwrap().keys().cloned().collect();
            sent.sort();
            let schema = json!({ "$ref": format!("#/components/schemas/{name}") });
            let (required, all) = names(&document, &schema);
            assert_eq!(sent, required, "{name}");
            assert_eq!(all.len(), required.len() + left_out, "{name}");
        }
    }

    fn view(mode: Mode, [total, migrated, skipped, failed]: [i32; 4]) -> JobView {
        let job = emaigrator_engine::Job {
            id: Uuid::nil(),
            tenant: TenantId::new(Uuid::max()).unwrap(),
            status: JobStatus::Running,
            mode,
            run_no: 1,
            preflight_no: 1,
            version: 1,
            from: None,
            to: None,
            is_batch: false,
            wizard_step: 5,
            include: vec![],
            exclude: vec![],
            since: None,
            before: None,
            store_subjects: false,
            keep_secrets_until: None,
            plan: None,
            error_code: None,
            created_at: datetime!(2027-01-31 08:00 UTC),
            started_at: None,
            finished_at: None,
            data_deleted_at: None,
            cancelling: false,
        };
        JobView {
            job,
            mailbox_count: 1,
            counts: emaigrator_engine::Counts {
                total,
                migrated,
                skipped,
                failed,
            },
            msgs_per_min: 7,
            throttled: true,
            folders_done: 1,
            folders_total: 10,
            backfilled: 1,
            connections: vec![],
        }
    }

    #[test]
    fn percent_is_the_share_of_messages_that_are_done() {
        for (counts, percent) in [
            ([20, 5, 0, 0], 25.0),
            ([5, 3, 1, 1], 100.0),
            ([3, 1, 0, 0], 33.3),
            ([3000, 2999, 0, 0], 99.9),
            ([40, 0, 40, 0], 100.0),
            ([0, 0, 0, 0], 0.0),
            ([i32::MAX, i32::MAX, 0, 0], 100.0),
        ] {
            let progress = progress(&view(Mode::Migrate, counts));
            assert_eq!(progress.percent, percent, "{counts:?}");
            assert!(progress.reconcile.is_none());
        }
    }

    #[test]
    fn a_reconcile_counts_each_message_once() {
        let shown = |counts| to_value(progress(&view(Mode::Reconcile, counts))).unwrap();
        let expected = json!({ "foldersDone": 1, "folderTotal": 10, "copied": 1, "backfilled": 1, "skipped": 1 });
        assert_eq!(shown([3, 1, 2, 0])["reconcile"], expected);
        assert_eq!(shown([9, 5, 0, 0])["reconcile"]["skipped"], 0);
        assert_eq!(shown([9, 5, 0, 0])["msgPerMin"], 7);
        assert_eq!(shown([9, 5, 0, 0])["throttled"], true);
    }

    #[test]
    fn shown_settings_can_be_sent_back() {
        let account = Some(Account::parse("a@old.example.com").unwrap());
        let imap = |port, tls| ConnectionSpec::Imap {
            host: "mail.example.com".to_owned(),
            port,
            tls,
            account: account.clone(),
        };
        let guid = "11111111-2222-3333-4444-555555555555".to_owned();
        for (auth, spec) in [
            (
                AuthMethod::ImapBasic,
                ConnectionSpec::WorkMail {
                    region: "eu-west-1".to_owned(),
                    account: account.clone(),
                },
            ),
            (AuthMethod::ImapBasic, imap(143, ImapTls::StartTls)),
            (AuthMethod::ImapBasic, imap(143, ImapTls::Implicit)),
            (
                AuthMethod::GraphAppOAuth,
                ConnectionSpec::Graph {
                    tenant_id: "contoso.com".to_owned(),
                    client_id: guid.clone(),
                    account: account.clone(),
                },
            ),
            (
                AuthMethod::GraphAppOAuth,
                ConnectionSpec::Graph {
                    tenant_id: guid.clone(),
                    client_id: guid,
                    account: None,
                },
            ),
        ] {
            let back = ConnectionSpec::parse(spec.provider(), auth, &settings(&spec));
            assert_eq!(back.unwrap(), spec);
        }
    }

    #[test]
    fn a_code_without_a_rule_is_an_unknown_error() {
        let known = explained(&ErrorCode::new("imap:auth-failed"));
        assert_eq!(known.code, "IMAP_AUTH_FAILED");
        assert_eq!(known.detail, "imap:auth-failed");
        let help = "https://emaigrator.com/docs/connectors/workmail-imap/";
        assert_eq!(known.help_url.as_deref(), Some(help));
        let unknown = explained(&ErrorCode::new("other:418:Teapot"));
        assert_eq!(unknown.code, "UNKNOWN_ERROR");
        assert_eq!(unknown.detail, "other:418:Teapot");
        assert!(!unknown.diagnosis.is_empty() && !unknown.suggestion.is_empty());
        assert!(unknown.help_url.is_none());
    }

    #[test]
    fn times_are_text_in_both_directions() {
        let sent = to_value(InviteResponse {
            link: String::new(),
            expires_at: datetime!(2027-01-31 08:00 UTC),
        });
        assert_eq!(sent.unwrap()["expiresAt"], "2027-01-31T08:00:00Z");
        let scope = |more: Value| {
            let mut scope = json!({ "isBatch": false, "pairs": [] });
            scope
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            serde_json::from_value::<ScopeRequest>(scope)
        };
        let day = scope(json!({ "since": "2026-01-31T08:00:00+02:00", "before": null })).unwrap();
        assert_eq!(day.since, Some(datetime!(2026-01-31 06:00 UTC)));
        assert_eq!((day.before, day.keep_secrets_until), (None, None));
        assert!(!day.store_subjects && day.exclude_folders.is_empty());
        assert!(scope(json!({ "since": "2026-01-31" })).is_err());
    }
}
