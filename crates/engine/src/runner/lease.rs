//! How long a worker may believe that a claimed item is its own.

use std::{
    future::poll_fn,
    pin::pin,
    sync::{Arc, Mutex, PoisonError},
    task::Poll,
    time::{Duration, SystemTime},
};

use tokio::{
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{GIVE_UP, HEARTBEAT, HEARTBEAT_TIMEOUT, LEASE, POLL, queue::Wish};

/// Every time the runner goes by. Only tests use others than the default.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub lease: Duration,
    pub heartbeat: Duration,
    pub heartbeat_timeout: Duration,
    /// Without a renewal for this long, a worker stops its own work.
    pub give_up: Duration,
    /// Between two looks at the queue, and between two looks at the wish of the user.
    pub poll: Duration,
    /// Before a mailbox is claimed again after `Unavailable`.
    pub unit_waits: [Duration; 4],
    /// Before the second, third and fourth try of one message.
    pub message_waits: [Duration; 3],
    /// For a throttle that names no time.
    pub throttle: Duration,
    /// Between two saves of the progress.
    pub progress: Duration,
    /// How long a stop waits for the messages in progress.
    pub shutdown: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        let s = Duration::from_secs;
        Self {
            lease: LEASE,
            heartbeat: HEARTBEAT,
            heartbeat_timeout: HEARTBEAT_TIMEOUT,
            give_up: GIVE_UP,
            poll: POLL,
            unit_waits: [s(5), s(30), s(120), s(300)],
            message_waits: [s(5), s(30), s(120)],
            throttle: s(10),
            progress: s(1),
            shutdown: s(20),
        }
    }
}

/// Time since a request was sent: the larger of the two clocks. The monotonic clock stands still while
/// a computer sleeps, but the lease goes on in the database. `None`: the wall clock was set back.
pub fn elapsed(mono: Duration, wall: Option<Duration>) -> Duration {
    wall.map_or(mono, |wall| wall.max(mono))
}

type Moment = (Instant, SystemTime);

struct Shared {
    /// The moment before the last request that renewed the lease.
    since: Mutex<Moment>,
    give_up: Duration,
    /// The renewals have ended.
    ended: CancellationToken,
}

impl Shared {
    fn since(&self) -> Moment {
        *self.since.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_too_old(&self) -> bool {
        let (mono, wall) = self.since();
        elapsed(mono.elapsed(), wall.elapsed().ok()) >= self.give_up
    }
}

/// Renews the lease of one item for as long as it lives.
pub struct LeaseGuard {
    shared: Arc<Shared>,
    renewals: JoinHandle<()>,
}

impl LeaseGuard {
    /// `since` is that of `Leased`. `renew` sends one heartbeat. Dropping the guard stops the renewals, so a panic ends as an expired lease.
    pub fn start<F, Fut>(since: Moment, timing: Timing, renew: F) -> Self
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = sqlx::Result<Option<Wish>>> + Send,
    {
        let shared = Arc::new(Shared {
            since: Mutex::new(since),
            give_up: timing.give_up,
            ended: CancellationToken::new(),
        });
        let kept = shared.clone();
        let renewals = tokio::spawn(async move {
            let mut sent = since.0;
            loop {
                sleep_until(sent + timing.heartbeat).await;
                // The computer may have slept: then somebody else can have the item.
                if kept.is_too_old() {
                    break;
                }
                let now = (Instant::now(), SystemTime::now());
                sent = now.0;
                match timeout(timing.heartbeat_timeout, renew()).await {
                    Ok(Ok(Some(_))) => {
                        *kept.since.lock().unwrap_or_else(PoisonError::into_inner) = now;
                    }
                    Ok(Ok(None)) => break,
                    // The next heartbeat asks again, until `give_up`.
                    Ok(Err(_)) | Err(_) => {}
                }
            }
            kept.ended.cancel();
        });
        Self { shared, renewals }
    }

    /// Ends when the lease is lost. Compares both clocks at every poll.
    pub async fn lost(&self) {
        let deadline = || self.shared.since().0 + self.shared.give_up;
        let mut ended = pin!(self.shared.ended.cancelled());
        let mut timer = pin!(sleep_until(deadline()));
        poll_fn(|cx| {
            loop {
                if self.shared.is_too_old() || ended.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(());
                }
                if timer.as_mut().poll(cx).is_pending() {
                    return Poll::Pending;
                }
                // It was set before the last renewal.
                timer.as_mut().reset(deadline());
            }
        })
        .await;
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.renewals.abort();
    }
}
