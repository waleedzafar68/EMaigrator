//! Job, mailbox and run states, and which action is allowed in which job status.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum JobStatus {
    Draft,
    PreFlight,
    AwaitingApproval,
    Running,
    Paused,
    Completed,
    Partial,
    Failed,
    Cancelled,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum MailboxStatus {
    Pending,
    Running,
    Completed,
    Partial,
    Failed,
    Cancelled,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema), schema(as = MigrationMode))]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Migrate,
    Reconcile,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    Edit,
    StartPreflight,
    Approve,
    Pause,
    Resume,
    Cancel,
    Rerun,
    Reconcile,
    RenewSecret,
    Discard,
    DeleteData,
}

/// CONTRACTS section 4 as code. The SQL statements and the tests take their status lists from here.
pub fn allowed_from(action: Action) -> &'static [JobStatus] {
    use JobStatus as S;
    match action {
        Action::Edit | Action::StartPreflight => &[S::Draft, S::AwaitingApproval],
        Action::Approve => &[S::AwaitingApproval],
        Action::Pause => &[S::Running],
        Action::Resume => &[S::Paused],
        Action::Cancel => &[S::PreFlight, S::AwaitingApproval, S::Running, S::Paused],
        Action::Rerun | Action::RenewSecret | Action::DeleteData => {
            &[S::Completed, S::Partial, S::Failed, S::Cancelled]
        }
        Action::Reconcile => &[S::Draft, S::Completed, S::Partial, S::Failed, S::Cancelled],
        Action::Discard => &[
            S::Draft,
            S::PreFlight,
            S::AwaitingApproval,
            S::Running,
            S::Paused,
        ],
    }
}
