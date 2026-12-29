//! `openapi.json`: the routes and every type of the wire.

use std::sync::LazyLock;

use axum::{http::header::CONTENT_TYPE, response::IntoResponse};
use emaigrator_core::{
    AuthMethod, Estimate, FolderPath, Issue, IssueType, JobStatus, MailboxStatus, Mode, ProviderId,
    RemediationAction, Severity, Side,
};
use utoipa::OpenApi;

use crate::{error::Code, router::api, wire};

/// Every name of the contract, also a type that no route returns yet.
#[derive(OpenApi)]
#[openapi(
    // Not the version of the crate: every release would change the file.
    info(title = "EMaigrator", version = "v1", description = "The API of the web app."),
    components(schemas(
        AuthMethod, Code, Estimate, FolderPath, Issue, IssueType, JobStatus, MailboxStatus, Mode, ProviderId,
        RemediationAction, Severity, Side,
        wire::AiExplanation, wire::ApiErrorBody, wire::ApproveRequest, wire::AuditEntry, wire::ConnectionRequest,
        wire::ConnectionTestResult, wire::ConnectionView, wire::Counts, wire::ExplainRequest, wire::Explained, wire::FolderResult,
        wire::InviteRequest, wire::InviteResponse, wire::LedgerStatus, wire::LoginRequest, wire::MailboxPair,
        wire::MailboxProgress, wire::Me, wire::Migration, wire::PageOf<wire::AuditEntry>,
        wire::PageOf<wire::Migration>, wire::People, wire::Person, wire::PreflightPlan, wire::Progress, wire::ProviderCapability,
        wire::ReconcileProgress, wire::RegisterRequest, wire::ResetConfirm, wire::ResetRequest, wire::Results,
        wire::ScopeForm, wire::ScopeRequest, wire::SetAdminRequest, wire::SetEndpointsRequest, wire::SetModeRequest, wire::StreamEvents,
    ))
)]
pub(crate) struct Document;

/// The text of `openapi.json`, with every route under its template, for example `/api/v1/migrations/{id}/approve`.
#[expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "the document is the same at every call, and a test makes it"
)]
pub fn openapi_json() -> String {
    let document = api().split_for_parts().1;
    document.to_pretty_json().expect("a document of plain data")
}

pub(crate) async fn document() -> impl IntoResponse {
    static TEXT: LazyLock<String> = LazyLock::new(openapi_json);
    ([(CONTENT_TYPE, "application/json")], TEXT.as_str())
}
