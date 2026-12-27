//! Ends the process when its runtime hangs. A container restarts a program that has ended, never one that is stuck.

use std::{
    io::{self, Write},
    process::exit,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

use crate::cli::Exit;

/// Looks without a beat between them that make a hang.
const LOOKS: u32 = 12;

/// Ends the process with exit code 5 when no task of this runtime gets a turn for `limit`.
///
/// It counts looks and reads no clock. When the whole process stands still (a laptop that sleeps, a debugger, a
/// computer under heavy load), the thread that looks stands still too: that costs one look, however long it takes.
/// One blocked task stops all others when its worker is the one that looks after the timers. So no calculation of a
/// minute on a worker.
/// shortcut: a blocked task on another worker is not seen. When that happens to somebody, let the loop of the engine
/// beat too.
#[expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "as thread::spawn, which takes no name"
)]
pub fn start(limit: Duration) {
    let step = limit / LOOKS;
    let beats = Arc::new(AtomicU64::new(0));
    let seen = Arc::downgrade(&beats);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(step).await;
            beats.fetch_add(1, Relaxed);
        }
    });
    // The name is what a look at the running program finds.
    let look = thread::Builder::new().name("watchdog".to_owned());
    let started = look.spawn(move || {
        let (mut last, mut silent) = (0, 0);
        while silent < LOOKS {
            thread::sleep(step);
            // The runtime has ended, and its tasks with it.
            let Some(beats) = seen.upgrade() else { return };
            let now = beats.load(Relaxed);
            silent = if now == last { silent + 1 } else { 0 };
            last = now;
        }
        // From a thread of its own: a full pipe behind standard error may be the reason of the hang.
        // Without that thread, when the system has none left, the process ends all the same.
        let _ = thread::Builder::new().spawn(move || {
            let text = "The program hangs: no timer fired for";
            let _ = writeln!(
                io::stderr(),
                "{text} {limit:?}. It ends, so that it can be started again."
            );
        });
        thread::sleep(Duration::from_millis(200));
        exit(Exit::Failed as i32);
    });
    started.expect("the system starts one more thread");
}
