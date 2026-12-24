//! The four counters, on the page that a Prometheus server reads.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use common::{Fake, approved, db, msg, ready, run_to_end};
use emaigrator_core::{ErrorClass, ErrorCode, JobStatus, MailError};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");

fn error(class: ErrorClass) -> MailError {
    MailError {
        class,
        code: ErrorCode::new("imap:command-no"),
    }
}

/// The value of this counter on the page, 0 when it is not there.
fn count(page: &PrometheusHandle, name: &str) -> u64 {
    let page = page.render();
    let value = page
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name} ")));
    value.map_or(0, |value| value.parse().unwrap())
}

#[tokio::test]
async fn g47_counters_move_with_the_ledger() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let page = recorder.handle();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let counts = || {
        [
            count(&page, "emaigrator_messages_migrated"),
            count(&page, "emaigrator_ratelimit_429"),
            count(&page, "emaigrator_dlq_parked"),
            count(&page, "emaigrator_messages_possible_duplicate"),
        ]
    };

    let (first, fake) = (db().await, Fake::new());
    fake.put(A.0, &["Inbox"], (1..=4).map(msg).collect());
    let throttled = ErrorClass::Throttled { retry_after: None };
    fake.fail("write 2", 1, error(throttled));
    fake.fail("write 3", 1, error(ErrorClass::Rejected));
    let job = approved(&first, &[A]).await;
    assert_eq!(run_to_end(&first, &fake, job).await, JobStatus::Partial);
    // A message with a Message-ID that is written again is no possible duplicate.
    assert_eq!(counts(), [3, 1, 1, 0]);

    let (second, fake) = (db().await, Fake::new());
    let mut bare = msg(1);
    bare.message_id = None;
    fake.put(A.0, &["Inbox"], vec![bare]);
    let passing = ErrorClass::Transient { retry_after: None };
    fake.fail("write 1", 1, error(passing));
    // The throttle of a scan counts too.
    fake.fail("list_folders", 1, error(throttled));
    let job = ready(&second, &[A]).await;
    second.store.start_preflight(second.me, job).await.unwrap();
    let engine = common::engine(&second, &fake);
    let scanned = engine.run_job(job, tokio_util::sync::CancellationToken::new());
    assert_eq!(scanned.await.unwrap(), JobStatus::AwaitingApproval);
    assert_eq!(counts(), [3, 2, 1, 0]);
    second.store.approve(second.me, job, vec![]).await.unwrap();
    assert_eq!(run_to_end(&second, &fake, job).await, JobStatus::Completed);
    assert_eq!(counts(), [4, 2, 1, 1]);
}
