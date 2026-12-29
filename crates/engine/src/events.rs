//! What changes in a job, for the pages that watch it.
//!
//! One task in each process reads for every stream: a job with 10,000 mailboxes would else be read twice a second for
//! each open page. A stream compares what was read with what it has told, so it tells the truth also after a lost bell,
//! a slow browser or a change that another process made.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::ErrorKind,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
    vec,
};

use emaigrator_core::{Access, ErrorCode, JobStatus, Mode};
use futures_util::stream::{self, BoxStream, StreamExt};
use sqlx::{PgPool, postgres::PgListener};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::{Instant, sleep, sleep_until},
};
use uuid::Uuid;

use crate::{
    JobView, Mailbox, Store, StoreError,
    jobs::{only, read_mailboxes, word},
    runner::{sql_state, within},
    view::read_each_view,
};

type R<T> = Result<T, StoreError>;

/// Between two looks at the rows. So a job has at most two rounds of events a second.
const REST: Duration = Duration::from_millis(500);
/// Between two looks when nobody rings.
const POLL: Duration = Duration::from_secs(5);
/// For one look. A connection that went silent would else let every page stand still without a word.
const LOOK: Duration = Duration::from_secs(10);
/// How many jobs a stream without a filter begins with.
const NEWEST: u16 = 500;
/// More changed mailboxes than this are one event without a mailbox.
const MANY: usize = 20;

/// Wire shape: `StreamEvents` of api.ts.
#[derive(Clone, Debug)]
pub enum Event {
    /// Always the first.
    Snapshot(Vec<JobProgress>),
    Progress(Box<JobProgress>),
    Status {
        job: Uuid,
        status: JobStatus,
    },
    /// A scan has ended.
    Preflight {
        job: Uuid,
        error: Option<ErrorCode>,
    },
}

/// `mailbox`: the one that changed. `None`: many did, or only the sums.
#[derive(Clone, Debug)]
pub struct JobProgress {
    pub view: JobView,
    pub mailbox: Option<Mailbox>,
}

/// A job and its mailboxes in one moment.
struct Seen {
    view: JobView,
    /// Empty unless the job runs, or ran at the look before: nothing else changes them alone.
    mailboxes: Vec<Mailbox>,
}

/// The jobs of one stream, newest first. `None`: one that it names is not there.
type Look = Option<Vec<Arc<Seen>>>;

/// An open stream, as the reader knows it.
struct Follower {
    tenant: Option<Uuid>,
    jobs: Option<Vec<Uuid>>,
    /// Without `jobs`, after the first look: none that is older.
    oldest: Option<Uuid>,
    to: watch::Sender<Look>,
}

/// Where the reader hears of a new stream. The first one starts it.
#[derive(Default)]
pub(crate) struct Reader(Mutex<Option<mpsc::UnboundedSender<Follower>>>);

impl Reader {
    fn follow(&self, pool: &PgPool, follower: Follower) {
        let mut reader = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A reader that crashed is replaced.
        let running = reader.take().filter(|reader| !reader.is_closed());
        let running = running.unwrap_or_else(|| {
            let (new, followers) = mpsc::unbounded_channel();
            tokio::spawn(read(pool.clone(), followers));
            new
        });
        // The stream ends when this fails.
        let _ = running.send(follower);
        *reader = Some(running);
    }
}

/// Until the store is gone.
async fn read(pool: PgPool, followers: mpsc::UnboundedReceiver<Follower>) {
    let bell = Notify::new();
    tokio::select! {
        () = listen(&pool, &bell) => {}
        () = look(&pool, &bell, followers) => {}
    }
}

/// Rings for each `NOTIFY`, and after each time without a connection.
async fn listen(pool: &PgPool, bell: &Notify) {
    loop {
        let connect = async {
            let mut listener = PgListener::connect_with(pool).await?;
            listener.eager_reconnect(false);
            // Not `listen`: the check that every setting has a reader would take it for the setting `listen`.
            listener.listen_all(["em_events"]).await?;
            Ok(listener)
        };
        if let Ok(mut listener) = within(LOOK, connect).await {
            bell.notify_one();
            while let Ok(Some(_)) = listener.try_recv().await {
                bell.notify_one();
            }
        }
        sleep(REST).await;
    }
}

/// Reads for all streams at once, as long as there is one.
async fn look(pool: &PgPool, bell: &Notify, mut new: mpsc::UnboundedReceiver<Follower>) {
    let mut followers: Vec<Follower> = Vec::new();
    let mut seen = HashMap::new();
    // Kept while nobody follows: their pages come back every few seconds.
    let mut unreadable = HashSet::new();
    loop {
        followers.extend(std::iter::from_fn(|| new.try_recv().ok()));
        followers.retain(|follower| !follower.to.is_closed());
        if followers.is_empty() {
            seen.clear();
            let Some(first) = new.recv().await else {
                return;
            };
            followers.push(first);
        }
        let next = Instant::now() + POLL;
        let look = look_once(pool, &mut followers, &mut seen, &mut unreadable);
        if let Err(error) = within(LOOK, look).await {
            let code = sql_state(&error);
            tracing::warn!(code, "the event streams end: {error}");
            // Each page opens a new one, and says until then that it has no connection.
            followers.clear();
        }
        sleep(REST).await;
        tokio::select! {
            () = bell.notified() => {}
            () = sleep_until(next) => {}
            Some(follower) = new.recv() => followers.push(follower),
        }
    }
}

/// The counts of such a job change without a new version.
fn runs(status: JobStatus) -> bool {
    matches!(status, JobStatus::Running | JobStatus::Paused)
}

/// One snapshot of the database: separate reads could pair an old count with a new status.
/// A job that cannot be read ends the streams that follow it. `unreadable`: those that the log already names.
async fn look_once(
    pool: &PgPool,
    followers: &mut Vec<Follower>,
    seen: &mut HashMap<Uuid, Arc<Seen>>,
    unreadable: &mut HashSet<Uuid>,
) -> R<()> {
    let snapshot = "begin isolation level repeatable read, read only";
    let mut tx = pool.begin_with(snapshot).await?;
    let mut lists = Vec::new();
    // By job: what the look before found, when it still holds.
    let mut now: HashMap<Uuid, Option<Arc<Seen>>> = HashMap::new();
    let mut with_mailboxes = Vec::new();
    for follower in &mut *followers {
        let is_new = follower.jobs.is_none() && follower.oldest.is_none();
        let rows = sqlx::query_file!(
            "src/sql/followed_jobs.sql",
            follower.tenant,
            follower.jobs.as_deref(),
            follower.oldest,
            is_new.then_some(i64::from(NEWEST))
        )
        .fetch_all(&mut *tx)
        .await?;
        if is_new {
            // Fewer: the stream follows every job.
            let last = rows.get(usize::from(NEWEST) - 1);
            follower.oldest = Some(last.map_or(Uuid::nil(), |row| row.id));
        }
        lists.push(rows.iter().map(|row| row.id).collect::<Vec<_>>());
        for row in rows {
            if now.contains_key(&row.id) {
                continue;
            }
            let before = seen.get(&row.id);
            // A status that nobody knows fails in the view too.
            let is_running = word(row.status).is_ok_and(runs);
            // Every other change raises the version, so an old job costs nothing.
            let same = before.filter(|seen| !is_running && seen.view.job.version == row.version);
            if same.is_none()
                && (is_running || before.is_some_and(|seen| runs(seen.view.job.status)))
            {
                with_mailboxes.push(row.id);
            }
            now.insert(row.id, same.cloned());
        }
    }
    let changed = now.iter().filter(|(_, same)| same.is_none());
    let changed: Vec<_> = changed.map(|(id, _)| *id).collect();
    let mut mailboxes: HashMap<Uuid, Vec<Mailbox>> = HashMap::new();
    let mut broken = HashSet::new();
    for (job, mailbox) in read_mailboxes(&mut tx, &with_mailboxes).await? {
        match mailbox {
            Ok(mailbox) => mailboxes.entry(job).or_default().push(mailbox),
            Err(_) => _ = broken.insert(job),
        }
    }
    for view in read_each_view(&mut tx, &changed)
        .await?
        .into_iter()
        .flatten()
    {
        let id = view.job.id;
        let mailboxes = mailboxes.remove(&id).unwrap_or_default();
        if !broken.contains(&id) {
            now.insert(id, Some(Arc::new(Seen { view, mailboxes })));
        }
    }
    tx.commit().await?;
    seen.clear();
    for (id, now) in now {
        if let Some(now) = now {
            unreadable.remove(&id);
            seen.insert(id, now);
        } else if unreadable.insert(id) {
            // Without the value: it can be the name of a folder or an address.
            tracing::warn!(job = %id, "a job cannot be read, so its event streams end");
        }
    }
    let mut lists = lists.into_iter();
    followers.retain(|follower| {
        let list = lists.next().unwrap_or_default();
        let jobs: Look = list.iter().map(|id| seen.get(id).cloned()).collect();
        // Later, a job that is gone is only forgotten.
        let is_first = follower.to.borrow().is_none();
        let named = follower.jobs.as_ref().map_or(0, Vec::len);
        let missing = is_first && list.len() < named;
        let is_readable = jobs.is_some();
        if is_readable {
            follower.to.send_replace(jobs.filter(|_| !missing));
        }
        is_readable
    });
    Ok(())
}

/// What one stream has told.
struct Told {
    looks: watch::Receiver<Look>,
    jobs: HashMap<Uuid, Arc<Seen>>,
    is_first: bool,
    /// Of the last look: the jobs still to compare, and the events of the one before them.
    open: vec::IntoIter<Arc<Seen>>,
    events: VecDeque<Event>,
}

impl Told {
    async fn next(&mut self) -> R<Event> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(event);
            }
            if let Some(now) = self.open.next() {
                let before = self.jobs.insert(now.view.job.id, now.clone());
                self.events = news(before.as_deref(), &now).into();
                continue;
            }
            // The reader has logged why it let go of this stream.
            let gone = |_| sqlx::Error::Io(ErrorKind::NotConnected.into());
            self.looks.changed().await.map_err(gone)?;
            let look = self.looks.borrow_and_update().clone();
            let look = look.ok_or(StoreError::NotFound)?;
            if self.is_first {
                self.is_first = false;
                let all = look.iter().map(|now| progress(now, None)).collect();
                self.jobs = look.into_iter().map(|now| (now.view.job.id, now)).collect();
                return Ok(Event::Snapshot(all));
            }
            self.open = look.into_iter();
        }
    }
}

fn progress(seen: &Seen, mailbox: Option<&Mailbox>) -> JobProgress {
    JobProgress {
        view: seen.view.clone(),
        mailbox: mailbox.cloned(),
    }
}

/// What to tell of a job, in this order: the counts, the end of a scan, the status that both led to.
fn news(before: Option<&Seen>, now: &Seen) -> Vec<Event> {
    let job = &now.view.job;
    let (id, status) = (job.id, job.status);
    let Some(before) = before else {
        return vec![Event::Status { job: id, status }];
    };
    let was = &before.view.job;
    let is_new_run = was.run_no != job.run_no;
    let is_new_scan = was.preflight_no != job.preflight_no;
    // A run or a scan can begin and end between two looks.
    let turned = was.status != status || is_new_run || is_new_scan;
    let has_ended = matches!(
        status,
        JobStatus::Completed | JobStatus::Partial | JobStatus::Failed | JobStatus::Cancelled
    );
    if has_ended && !turned {
        return vec![];
    }
    let mut events = Vec::new();

    // The list itself changes only in a draft. So it is the same one, or this is a new run.
    let pairs = before.mailboxes.iter().zip(&now.mailboxes);
    let changed = pairs.filter(|(before, now)| before != now);
    let changed: Vec<_> = changed.map(|(_, now)| now).take(MANY + 1).collect();
    let has_other_news = sums(&before.view) != sums(&now.view);
    // A page can still get the rows of the run before, so after a new run it reads all.
    if is_new_run || changed.len() > MANY || changed.is_empty() && has_other_news {
        events.push(Event::Progress(Box::new(progress(now, None))));
    } else {
        let each = changed
            .into_iter()
            .map(|mailbox| progress(now, Some(mailbox)));
        events.extend(each.map(|progress| Event::Progress(Box::new(progress))));
    }

    if is_new_scan || was.status == JobStatus::PreFlight {
        let error = job.error_code.clone();
        let ended = match status {
            JobStatus::PreFlight => false,
            // Without an error the plan is gone again: somebody edited the job.
            JobStatus::Draft => error.is_some(),
            // Not cancelled before the approval.
            _ => status != JobStatus::Cancelled || job.run_no > 0,
        };
        if ended {
            events.push(Event::Preflight { job: id, error });
        }
    }
    // Two opposite presses between two looks leave the same status. A page can still show the answer to the first.
    let is_pressed = runs(status) && was.version != job.version;
    if turned || is_pressed {
        events.push(Event::Status { job: id, status });
    }
    events
}

/// What a page shows of a job and no mailbox row may tell: a wait that is over, a folder that is done.
fn sums(view: &JobView) -> impl PartialEq {
    let folders = (view.folders_done, view.folders_total, view.backfilled);
    // `None` in the other mode, so a change of the mode is one too.
    let folders = (view.job.mode == Mode::Reconcile).then_some(folders);
    (view.counts, view.throttled, view.job.cancelling, folders)
}

impl Store {
    /// NOTIFY is only a doorbell. The stream reads rows, and polls every 5 s without a doorbell.
    /// The first event is the snapshot, or `NotFound` when one of `jobs` is not there. After an error the stream ends.
    pub fn events(&self, access: Access, jobs: Option<Vec<Uuid>>) -> BoxStream<'static, R<Event>> {
        let jobs = jobs.map(|mut jobs| {
            jobs.sort_unstable();
            jobs.dedup();
            jobs
        });
        let (to, looks) = watch::channel(None);
        let follower = Follower {
            tenant: only(access),
            jobs,
            oldest: None,
            to,
        };
        self.reader.follow(self.pool(), follower);
        let told = Told {
            looks,
            jobs: HashMap::new(),
            is_first: true,
            open: vec![].into_iter(),
            events: VecDeque::new(),
        };
        let events = stream::unfold(Some(told), async |told| {
            let mut told = told?;
            let event = told.next().await;
            let told = event.is_ok().then_some(told);
            Some((event, told))
        });
        events.boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_crashed_reader_is_replaced() {
        let (gone, _) = mpsc::unbounded_channel();
        let reader = Reader(Mutex::new(Some(gone)));
        let (to, _looks) = watch::channel(None);
        let follower = Follower {
            tenant: None,
            jobs: None,
            oldest: None,
            to,
        };
        let pool = PgPool::connect_lazy("postgres://127.0.0.1:1/none").unwrap();
        reader.follow(&pool, follower);
        assert!(!reader.0.lock().unwrap().as_ref().unwrap().is_closed());
    }
}
