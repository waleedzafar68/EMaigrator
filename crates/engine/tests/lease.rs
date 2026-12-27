use std::{
    future::pending,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use emaigrator_engine::{LeaseGuard, Timing, elapsed, queue::Wish};
use tokio::time::{Instant, sleep, timeout};

fn s(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn now() -> (Instant, SystemTime) {
    (Instant::now(), SystemTime::now())
}

/// Counts the calls of `renew`.
#[derive(Clone, Default)]
struct Calls(Arc<AtomicUsize>);

impl Calls {
    fn add(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

#[tokio::test(start_paused = true)]
async fn failing_renewals_end_the_lease_after_45_seconds() {
    let since = now();
    let guard = LeaseGuard::start(since, Timing::default(), || async {
        Err(sqlx::Error::PoolTimedOut)
    });
    timeout(s(600), guard.lost()).await.unwrap();
    assert_eq!(since.0.elapsed(), s(45));

    let since = now();
    let guard = LeaseGuard::start(since, Timing::default(), pending);
    timeout(s(600), guard.lost()).await.unwrap();
    assert_eq!(since.0.elapsed(), s(45));
}

#[tokio::test(start_paused = true)]
async fn an_empty_answer_ends_the_lease_at_once() {
    let since = now();
    let guard = LeaseGuard::start(since, Timing::default(), || async { Ok(None) });
    timeout(s(600), guard.lost()).await.unwrap();
    assert_eq!(since.0.elapsed(), s(20));
}

#[tokio::test(start_paused = true)]
async fn good_renewals_keep_the_lease() {
    let calls = Calls::default();
    let counted = calls.clone();
    let guard = LeaseGuard::start(now(), Timing::default(), move || {
        counted.add();
        async { Ok(Some(Wish::Run)) }
    });
    assert!(timeout(s(600), guard.lost()).await.is_err());
    assert!((29..=31).contains(&calls.get()), "{}", calls.get());
}

/// The lease is lost after 45 s, and a second renewal comes in time only when the first one is given up.
#[tokio::test(start_paused = true)]
async fn a_renewal_without_an_answer_is_given_up_and_sent_again() {
    let calls = Calls::default();
    let counted = calls.clone();
    let guard = LeaseGuard::start(now(), Timing::default(), move || {
        counted.add();
        let is_first = counted.get() == 1;
        async move {
            if is_first {
                pending::<()>().await;
            }
            Ok(Some(Wish::Run))
        }
    });
    assert!(timeout(s(600), guard.lost()).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_computer_that_slept_has_lost_its_lease() {
    let two_hours = s(2 * 60 * 60);
    assert_eq!(elapsed(s(10), Some(two_hours)), two_hours);
    assert_eq!(elapsed(s(10), None), s(10));

    let calls = Calls::default();
    let counted = calls.clone();
    let slept = (Instant::now(), SystemTime::now() - s(46));
    let guard = LeaseGuard::start(slept, Timing::default(), move || {
        counted.add();
        async { Ok(Some(Wish::Run)) }
    });
    // No time at all: only a first poll that is ready can end before it.
    timeout(Duration::ZERO, guard.lost()).await.unwrap();
    assert_eq!(calls.get(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_lease_counts_from_the_start_of_a_slow_renewal() {
    let calls = Calls::default();
    let counted = calls.clone();
    let since = now();
    let guard = LeaseGuard::start(since, Timing::default(), move || {
        counted.add();
        let is_first = counted.get() == 1;
        async move {
            if !is_first {
                return Err(sqlx::Error::PoolTimedOut);
            }
            sleep(s(4)).await;
            Ok(Some(Wish::Run))
        }
    });
    timeout(s(600), guard.lost()).await.unwrap();
    // The renewal was sent after 20 s and answered after 24 s.
    assert_eq!(since.0.elapsed(), s(20 + 45));
}

#[tokio::test(start_paused = true)]
async fn no_renewal_is_sent_after_the_computer_slept() {
    let ms = Duration::from_millis;
    let timing = Timing {
        heartbeat: ms(100),
        give_up: ms(400),
        ..Timing::default()
    };
    let calls = Calls::default();
    let counted = calls.clone();
    let guard = LeaseGuard::start(now(), timing, move || {
        counted.add();
        async { Ok(Some(Wish::Run)) }
    });
    sleep(ms(150)).await;
    assert_eq!(calls.get(), 1);
    // The clock of `tokio` stands still in this test, only the wall clock goes on: as in a sleep.
    std::thread::sleep(ms(450));
    sleep(ms(100)).await;
    assert_eq!(calls.get(), 1);
    timeout(Duration::ZERO, guard.lost()).await.unwrap();
}

#[test]
fn timing_defaults_are_the_contract() {
    let timing = Timing::default();
    assert_eq!(timing.lease, s(60));
    assert_eq!(timing.heartbeat, s(20));
    assert_eq!(timing.heartbeat_timeout, s(5));
    assert_eq!(timing.give_up, s(45));
    assert_eq!(timing.poll, s(2));
    assert_eq!(timing.unit_waits, [s(5), s(30), s(120), s(300)]);
    assert_eq!(timing.message_waits, [s(5), s(30), s(120)]);
    assert_eq!(timing.throttle, s(10));
    assert_eq!(timing.progress, s(1));
    assert_eq!(timing.shutdown, s(20));
}
