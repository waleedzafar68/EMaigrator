//! Every JSON body and event of the API. `openapi.json` comes from these types, so a change here changes the web app.
//!
//! - `T | null` on the wire: `Option<T>` with `schema(required)`.
//! - A field that may be left out: `skip_serializing_if`, and `schema(nullable = false)` when it is never `null`.
//! - What a caller sends has `deny_unknown_fields`: a misspelled `excludeFolders` must not copy mail that somebody left out.
//! - A secret is a `SecretString`, and no type here has a `Debug`.

use std::collections::BTreeMap;

use emaigrator_core::{
    AuthMethod, Estimate, FolderPath, Issue, JobStatus, MailboxStatus, Mode, ProviderId,
    RemediationAction,
};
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

#[derive(Deserialize, ToSchema)]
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

// Pre-flight

#[derive(Serialize, ToSchema)]
pub struct PreflightPlan {
    pub scanning: bool,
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

/// One entry for every issue whose `options` is not empty, or 409 `UNRESOLVED_ISSUES`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveRequest {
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
    pub failures: Vec<Failures>,
    #[schema(required)]
    pub duration_seconds: Option<i64>,
    #[serde(with = "rfc3339::option")]
    #[schema(required)]
    pub log_deletes_at: Option<OffsetDateTime>,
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
    pub status: LedgerStatus,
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
    pub progress: Progress,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub migration_id: Uuid,
    pub mode: Mode,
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

#[cfg(test)]
mod tests {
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

    fn progress() -> Progress {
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
        is_strict::<ApproveRequest>(json!({ "resolutions": [answer] }));
        // A new type needs a line above.
        let types = include_str!("wire.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let derives = types.split("#[derive(").skip(1);
        let types = derives.filter(|rest| rest.split(")]").next().unwrap().contains("Deserialize"));
        assert_eq!(types.count(), 13);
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
        };
        let folder = FolderResult {
            mailbox_id: id,
            source: path(),
            dest: path(),
            counts: COUNTS,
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
            failures: vec![],
            duration_seconds: None,
            log_deletes_at: None,
        };
        let audit = AuditEntry {
            id: "1".to_owned(),
            mailbox_id: id,
            subject: None,
            message_id: None,
            date: None,
            source_folder: path(),
            dest_folder: path(),
            status: LedgerStatus::Migrated,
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
            progress: progress(),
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
            ("MailboxProgress", to_value(mailbox), 0),
            ("Progress", to_value(progress()), 0),
            ("ConnectionView", to_value(connection), 0),
            ("Connections", to_value(&migration.connections), 0),
            ("Migration", to_value(&migration), 0),
            ("PageOf_Migration", to_value(page), 0),
            ("FolderResult", to_value(folder), 0),
            ("Results", to_value(results), 0),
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
