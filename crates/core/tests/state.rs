use emaigrator_core::{Action, JobStatus, MailDestination, MailSource, WriteJournal, allowed_from};

/// The state table of the contract, written again as text: an action, then the statuses it is allowed from.
const TABLE: &str = "
    Edit Draft AwaitingApproval
    StartPreflight Draft AwaitingApproval
    Approve AwaitingApproval
    Pause Running
    Resume Paused
    Cancel PreFlight AwaitingApproval Running Paused
    Rerun Completed Partial Failed Cancelled
    Reconcile Draft Completed Partial Failed Cancelled
    RenewSecret Completed Partial Failed Cancelled
    Discard Draft PreFlight AwaitingApproval Running Paused
    DeleteData Completed Partial Failed Cancelled
";

#[test]
fn g62_the_state_table_allows_only_the_listed_pairs() {
    use Action as A;
    use JobStatus as S;
    let actions = [
        A::Edit,
        A::StartPreflight,
        A::Approve,
        A::Pause,
        A::Resume,
        A::Cancel,
        A::Rerun,
        A::Reconcile,
        A::RenewSecret,
        A::Discard,
        A::DeleteData,
    ];
    let statuses = [
        S::Draft,
        S::PreFlight,
        S::AwaitingApproval,
        S::Running,
        S::Paused,
        S::Completed,
        S::Partial,
        S::Failed,
        S::Cancelled,
    ];
    let (mut allowed, mut refused) = (0, 0);
    for action in actions {
        let name = format!("{action:?}");
        let listed: Vec<&str> = TABLE
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|words| words.first() == Some(&name.as_str()))
            .map(|words| words[1..].to_vec())
            .unwrap();
        for status in statuses {
            let expected = listed.contains(&format!("{status:?}").as_str());
            assert_eq!(
                allowed_from(action).contains(&status),
                expected,
                "{action:?} from {status:?}"
            );
            if expected {
                allowed += 1;
            } else {
                refused += 1;
            }
        }
    }
    assert_eq!((allowed, refused), (33, 66));
}

#[test]
fn the_traits_are_object_safe() {
    let _: Option<Box<dyn MailSource>> = None;
    let _: Option<Box<dyn MailDestination>> = None;
    let _: Option<&dyn WriteJournal> = None;
}
