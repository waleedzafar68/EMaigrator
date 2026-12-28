//! Holds every request back until the provider's limits allow it.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use emaigrator_core::LimitSettings;
use time::OffsetDateTime;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

const SHORTEST_WAIT: Duration = Duration::from_millis(1);
/// Also the longest `Retry-After` the program believes.
pub(crate) const LONGEST_WAIT: Duration = Duration::from_hours(1);
const WAIT_WITHOUT_HEADER: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
pub struct Rates {
    pub requests_per_second: f64,
    pub burst: f64,
    pub bytes_per_second: f64,
    pub byte_burst: f64,
    pub open: usize,
}

impl Rates {
    /// The burst and the refill together stay inside the limit of each window.
    pub fn graph(limits: &LimitSettings) -> Self {
        let requests = f64::from(limits.graph_requests_per_10_min);
        let burst = (requests / 250.0).max(1.0);
        let bytes = f64::from(limits.graph_upload_mb_per_5_min) * 1_000_000.0;
        let byte_burst = bytes / 10.0;
        Self {
            // `max`: a limit of 1 is all burst, and without a refill the second request waits for ever.
            requests_per_second: (requests - burst).max(1.0) / 600.0,
            burst,
            bytes_per_second: (bytes - byte_burst) / 300.0,
            byte_burst,
            open: limits.graph_open_requests as usize,
        }
    }

    /// Counted in quota units: an import costs 25. At most one second of them is saved up, and the
    /// refill leaves room for it: no minute has more than the limit.
    pub fn gmail(limits: &LimitSettings) -> Self {
        let units = f64::from(limits.gmail_imports_per_second) * 25.0;
        Self {
            requests_per_second: units * 59.0 / 60.0,
            burst: units,
            bytes_per_second: f64::INFINITY,
            byte_burst: f64::INFINITY,
            open: 4,
        }
    }

    /// Only the number of open sessions is limited.
    pub fn imap(limits: &LimitSettings) -> Self {
        Self {
            requests_per_second: f64::INFINITY,
            burst: f64::INFINITY,
            bytes_per_second: f64::INFINITY,
            byte_burst: f64::INFINITY,
            open: limits.imap_connections as usize,
        }
    }
}

/// Requests, bytes and open requests for one destination or source mailbox.
/// A local "no" waits and changes no rate. Only a server's 429 halves the rate (floor 0.05); each success adds 0.02 up to 1.0.
pub struct Pacer {
    rates: Rates,
    slots: Arc<Semaphore>,
    /// Held while a caller waits for its tokens: first come, first served. Without it smaller
    /// requests take the tokens that a large one waits for, for ever.
    turn: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

/// One of the open-request slots, until it is dropped.
pub struct Permit {
    _slot: Option<OwnedSemaphorePermit>,
}

struct State {
    requests: f64,
    bytes: f64,
    factor: f64,
    /// Up to here `requests` and `bytes` are filled.
    filled: Instant,
    blocked: Option<Instant>,
}

impl State {
    fn fill(&mut self, rates: &Rates, now: Instant) {
        let seconds = now.duration_since(self.filled).as_secs_f64() * self.factor;
        self.filled = now;
        // An endless rate times zero seconds is NaN, and `min` then gives the burst.
        self.requests = (self.requests + seconds * rates.requests_per_second).min(rates.burst);
        self.bytes = (self.bytes + seconds * rates.bytes_per_second).min(rates.byte_burst);
    }

    /// Takes the tokens, or says how long to wait and takes nothing.
    fn take(&mut self, rates: &Rates, requests: f64, bytes: f64) -> Result<(), Duration> {
        let now = Instant::now();
        if let Some(blocked) = self.blocked.filter(|blocked| *blocked > now) {
            return Err(blocked - now);
        }
        self.fill(rates, now);
        // More than the burst is granted from a full bucket and leaves a debt.
        let missing_requests = requests.min(rates.burst) - self.requests;
        let missing_bytes = bytes.min(rates.byte_burst) - self.bytes;
        if missing_requests <= 0.0 && missing_bytes <= 0.0 {
            self.requests -= requests;
            self.bytes -= bytes;
            self.factor = (self.factor + 0.02).min(1.0);
            return Ok(());
        }
        let seconds = (missing_requests / rates.requests_per_second)
            .max(missing_bytes / rates.bytes_per_second)
            / self.factor;
        Err(Duration::try_from_secs_f64(seconds)
            .unwrap_or(LONGEST_WAIT)
            .clamp(SHORTEST_WAIT, LONGEST_WAIT))
    }
}

impl Pacer {
    pub fn new(rates: Rates) -> Arc<Self> {
        Arc::new(Self {
            rates,
            slots: Arc::new(Semaphore::new(rates.open)),
            turn: tokio::sync::Mutex::new(()),
            state: Mutex::new(State {
                requests: rates.burst,
                bytes: rates.byte_burst,
                factor: 1.0,
                filled: Instant::now(),
                blocked: None,
            }),
        })
    }

    /// Waits. Dropping the permit frees one of the open-request slots. The connector takes one permit for each Graph or Gmail request; an IMAP session holds one while it is open.
    /// More than the burst is granted once the bucket is full, and leaves a debt that the next caller waits for.
    /// First come, first served: a waiting call that is kept but no longer polled blocks every other request of this mailbox, so drop it before the next request.
    pub async fn acquire(&self, requests: u32, bytes: u64) -> Permit {
        #[expect(
            clippy::cast_precision_loss,
            reason = "exact up to 2^53, far above any request"
        )]
        let bytes = bytes as f64;
        // `ok`: it fails only for a closed semaphore, and nothing closes this one.
        let slot = Arc::clone(&self.slots).acquire_owned().await.ok();
        let _turn = self.turn.lock().await;
        loop {
            let taken = self.lock().take(&self.rates, f64::from(requests), bytes);
            match taken {
                Ok(()) => return Permit { _slot: slot },
                Err(wait) => tokio::time::sleep(wait).await,
            }
        }
    }

    /// Keeps the later of two waits. At least 1 ms, at most 1 hour, whatever the server says.
    pub fn throttled(&self, wait: Option<Duration>) {
        let wait = wait
            .unwrap_or(WAIT_WITHOUT_HEADER)
            .clamp(SHORTEST_WAIT, LONGEST_WAIT);
        let now = Instant::now();
        let mut state = self.lock();
        // The time until now still counts at the old rate.
        state.fill(&self.rates, now);
        state.factor = (state.factor * 0.5).max(0.05);
        state.blocked = state.blocked.max(Some(now + wait));
    }

    pub fn blocked_until(&self) -> Option<OffsetDateTime> {
        let blocked = self.lock().blocked?;
        let left = blocked.checked_duration_since(Instant::now())?;
        (!left.is_zero()).then(|| OffsetDateTime::now_utc() + left)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::LimitSettings;

    use super::*;

    const TEN_A_SECOND: Rates = Rates {
        requests_per_second: 10.0,
        burst: 20.0,
        bytes_per_second: f64::INFINITY,
        byte_burst: f64::INFINITY,
        open: 4,
    };

    fn assert_factor(pacer: &Pacer, expected: f64) {
        let factor = pacer.lock().factor;
        assert!(
            (factor - expected).abs() < 1e-9,
            "{factor} is not {expected}"
        );
    }

    async fn timed(pacer: &Pacer, requests: u32, bytes: u64) -> Duration {
        let start = Instant::now();
        drop(pacer.acquire(requests, bytes).await);
        start.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn g29_a_wait_of_37_seconds_is_kept_and_a_local_wait_costs_nothing() {
        let rates = Rates::graph(&LimitSettings::default());
        assert!((rates.requests_per_second - 16.6).abs() < 1e-9);
        let pacer = Pacer::new(rates);
        for _ in 0..40 {
            assert_eq!(timed(&pacer, 1, 0).await, Duration::ZERO);
        }
        assert!(timed(&pacer, 1, 0).await > Duration::ZERO);
        assert_factor(&pacer, 1.0);

        pacer.throttled(Some(Duration::from_secs(37)));
        assert_factor(&pacer, 0.5);
        assert!(timed(&pacer, 1, 0).await >= Duration::from_secs(37));
        assert_factor(&pacer, 0.52);
    }

    /// A server's wait also holds back a caller that was already waiting for its turn.
    #[tokio::test(start_paused = true)]
    async fn a_wait_that_comes_later_holds_a_waiting_caller() {
        let pacer = Pacer::new(TEN_A_SECOND);
        drop(pacer.acquire(20, 0).await);
        let other = Arc::clone(&pacer);
        let waiting = tokio::spawn(async move { timed(&other, 1, 0).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        pacer.throttled(Some(Duration::from_secs(5)));
        assert!(waiting.await.unwrap() >= Duration::from_millis(5050));
    }

    #[tokio::test(start_paused = true)]
    async fn g132_200_messages_wait_instead_of_failing() {
        let pacer = Pacer::new(TEN_A_SECOND);
        let start = Instant::now();
        for _ in 0..200 {
            drop(pacer.acquire(1, 0).await);
        }
        let took = start.elapsed();
        assert!(
            (Duration::from_secs(18)..Duration::from_secs(19)).contains(&took),
            "{took:?}"
        );
        assert_factor(&pacer, 1.0);
    }

    #[tokio::test(start_paused = true)]
    async fn o04_graph_defaults_are_the_published_limits() {
        let rates = Rates::graph(&LimitSettings::default());
        assert_eq!(rates.open, 4);
        for (seconds, bytes, limit) in [(600, 0, 10_000), (300, 3_932_160, 150_000_000)] {
            let pacer = Pacer::new(rates);
            let start = Instant::now();
            let mut used = 0;
            loop {
                drop(pacer.acquire(1, bytes).await);
                if start.elapsed() > Duration::from_secs(seconds) {
                    break;
                }
                used += bytes.max(1);
            }
            assert!(used <= limit, "{used}");
            // And the limit is used, not only kept.
            assert!(used > limit / 10 * 9, "{used}");
        }
    }

    /// The limit of Google counts every minute, wherever it begins.
    #[tokio::test(start_paused = true)]
    async fn no_minute_of_a_gmail_mailbox_has_more_than_6000_units() {
        let rates = Rates::gmail(&LimitSettings::default());
        assert_eq!(rates.open, 4);
        for units in [1, 5, 20, 60] {
            let (pacer, start) = (Pacer::new(rates), Instant::now());
            let mut used = 0;
            loop {
                drop(pacer.acquire(units, 0).await);
                if start.elapsed() > Duration::from_mins(1) {
                    break;
                }
                used += units;
            }
            assert!((5_900..=6_000).contains(&used), "{units}: {used}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn core_new_11_a_short_wait_never_replaces_a_long_one() {
        let pacer = Pacer::new(TEN_A_SECOND);
        for wait in [
            Duration::from_mins(1),
            Duration::from_secs(1),
            Duration::ZERO,
        ] {
            pacer.throttled(Some(wait));
        }
        assert!(timed(&pacer, 1, 0).await >= Duration::from_mins(1));
        assert_eq!(pacer.blocked_until(), None);

        let pacer = Pacer::new(TEN_A_SECOND);
        pacer.throttled(None);
        pacer.throttled(None);
        assert_factor(&pacer, 0.25);
        for _ in 2..20 {
            pacer.throttled(None);
        }
        assert_factor(&pacer, 0.05);
        assert!(timed(&pacer, 1, 0).await >= Duration::from_secs(10));

        let pacer = Pacer::new(TEN_A_SECOND);
        assert_eq!(pacer.blocked_until(), None);
        pacer.throttled(Some(Duration::MAX));
        let ahead = pacer.blocked_until().unwrap() - OffsetDateTime::now_utc();
        assert!(
            (ahead.as_seconds_f64() - 3600.0).abs() < 1.0,
            "{ahead} is not an hour"
        );
    }

    /// WRK-20: the refill follows the factor, not only the numbers of `assert_factor`.
    #[tokio::test(start_paused = true)]
    async fn after_a_throttle_half_as_many_are_granted_in_the_same_time() {
        let grants = async |throttled: bool| {
            let pacer = Pacer::new(TEN_A_SECOND);
            drop(pacer.acquire(20, 0).await);
            if throttled {
                pacer.throttled(Some(Duration::ZERO));
            }
            let (start, mut grants) = (Instant::now(), 0);
            loop {
                drop(pacer.acquire(1, 0).await);
                if start.elapsed() > Duration::from_millis(1050) {
                    return grants;
                }
                grants += 1;
            }
        };
        assert_eq!(grants(false).await, 10);
        // Each grant brings the rate up a little: five in 0.93 s, the sixth would come after 1.09 s.
        assert_eq!(grants(true).await, 5);
    }

    #[tokio::test(start_paused = true)]
    async fn core_new_12_one_clock_and_no_wait_for_ever() {
        let pacer = Pacer::new(TEN_A_SECOND);
        assert_eq!(timed(&pacer, 25, 0).await, Duration::ZERO);
        let took = timed(&pacer, 1, 0).await;
        assert!(
            (Duration::from_millis(600)..Duration::from_millis(605)).contains(&took),
            "{took:?}"
        );

        // The smallest limits that the settings accept.
        let pacer = Pacer::new(Rates::graph(&LimitSettings {
            graph_requests_per_10_min: 1,
            graph_upload_mb_per_5_min: 1,
            ..LimitSettings::default()
        }));
        for _ in 0..3 {
            let took = timed(&pacer, 1, 3_932_160).await;
            assert!(took <= Duration::from_mins(30), "{took:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_wait_takes_nothing() {
        let pacer = Pacer::new(TEN_A_SECOND);
        drop(pacer.acquire(20, 0).await);
        let short = Duration::from_millis(10);
        for _ in 0..10 {
            assert!(
                tokio::time::timeout(short, pacer.acquire(15, 0))
                    .await
                    .is_err()
            );
        }
        // 0.1 s of the ten stopped waits, and 1.4 s more for the other 14.
        let took = timed(&pacer, 15, 0).await;
        assert!(
            (Duration::from_millis(1350)..Duration::from_millis(1410)).contains(&took),
            "{took:?}"
        );
        assert_eq!(pacer.slots.available_permits(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_place_in_the_queue_takes_nothing() {
        let pacer = Pacer::new(TEN_A_SECOND);
        drop(pacer.acquire(20, 0).await);
        let other = Arc::clone(&pacer);
        let first = tokio::spawn(async move { timed(&other, 20, 0).await });
        tokio::task::yield_now().await;
        // Behind `first`, which needs 2 s.
        let short = Duration::from_millis(100);
        let second = tokio::time::timeout(short, pacer.acquire(1, 0));
        assert!(second.await.is_err());
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        // 0.1 s have passed, and 1.4 s more for the other 14.
        let took = timed(&pacer, 15, 0).await;
        assert!(
            (Duration::from_millis(1390)..Duration::from_millis(1410)).contains(&took),
            "{took:?}"
        );
        assert_eq!(pacer.slots.available_permits(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn core_new_12_a_large_request_is_not_overtaken_for_ever() {
        let pacer = Pacer::new(Rates::graph(&LimitSettings::default()));
        let other = Arc::clone(&pacer);
        let small = tokio::spawn(async move {
            loop {
                drop(other.acquire(1, 1_000_000).await);
            }
        });
        // Until the small ones have used up the burst.
        tokio::time::sleep(Duration::from_mins(1)).await;
        let large = tokio::time::timeout(Duration::from_mins(1), pacer.acquire(1, 3_932_160));
        assert!(large.await.is_ok());
        small.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn an_imap_pacer_limits_only_the_open_sessions() {
        let pacer = Pacer::new(Rates::imap(&LimitSettings::default()));
        let start = Instant::now();
        for _ in 0..1000 {
            drop(pacer.acquire(1, u64::MAX).await);
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
        let _open = (pacer.acquire(1, 0).await, pacer.acquire(1, 0).await);
        let third = tokio::time::timeout(Duration::from_hours(1), pacer.acquire(1, 0));
        assert!(third.await.is_err());
    }
}
