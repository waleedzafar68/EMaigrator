//! The watchdog of `serve` ends its process, so each case is a child: this test, started again.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    env, io,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use emaigrator::watchdog;

const NAME: &str = "g90_a_blocked_runtime_ends_the_process";
const CASE: &str = "WATCHDOG_CHILD";
const LIMIT: Duration = Duration::from_secs(1);

fn child(case: &str) {
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    let runtime = runtime.worker_threads(1).enable_time().build().unwrap();
    let blocked = case.starts_with("blocked");
    // What a full pipe behind standard error does to every task that logs.
    let silent = case == "blocked_in_a_log_line";
    let in_parts = case == "in_parts";
    runtime.block_on(async {
        watchdog::start(LIMIT);
        // On the one worker, where the watchdog's own task runs too.
        let work = tokio::spawn(async move {
            // Stops that add up to more than the limit, with a turn for the others after each.
            for _ in 0..if in_parts { 5 } else { 0 } {
                thread::sleep(LIMIT / 2);
                tokio::time::sleep(LIMIT / 4).await;
            }
            let _held = silent.then(|| io::stderr().lock());
            if blocked {
                thread::sleep(LIMIT * 30);
            }
        });
        work.await.unwrap();
        tokio::time::sleep(LIMIT * if case == "halted" { 9 } else { 4 }).await;
    });
    // A runtime that has ended is not a hang.
    drop(runtime);
    thread::sleep(LIMIT * 2);
}

fn start(case: &str) -> Child {
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", NAME, "--nocapture"]);
    command.env(CASE, case).stderr(Stdio::piped());
    command.stdout(Stdio::null()).spawn().unwrap()
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A busy computer makes one or two ends late, a slow watchdog more.
fn ends_in_time(case: &str) {
    let in_time = (0..5).filter(|_| {
        let since = Instant::now();
        let ended = start(case).wait_with_output().unwrap();
        let took = since.elapsed();
        assert_eq!(ended.status.code(), Some(5), "{case}: {}", text(&ended));
        // The one that holds standard error cannot print.
        if case == "blocked" {
            assert_eq!(text(&ended).lines().count(), 1, "{}", text(&ended));
            assert!(text(&ended).contains("hangs"), "{}", text(&ended));
        }
        println!("{case}: {took:?}");
        took < LIMIT * 5 / 2
    });
    assert_eq!(in_time.take(3).count(), 3, "{case}");
}

#[test]
fn g90_a_blocked_runtime_ends_the_process() {
    if let Ok(case) = env::var(CASE) {
        return child(&case);
    }
    let healthy = start("healthy");
    let in_parts = start("in_parts");
    // The whole process stands still for longer than the limit, again and again: a laptop that sleeps, a debugger,
    // a computer under heavy load.
    let halted = start("halted");
    let signal = |name: &str| {
        let pid = halted.id().to_string();
        let sent = Command::new("kill").args([name, &pid]).status();
        assert!(sent.unwrap().success());
    };
    thread::scope(|scope| {
        for case in ["blocked", "blocked_in_a_log_line"] {
            scope.spawn(move || ends_in_time(case));
        }
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(20));
            signal("-STOP");
            thread::sleep(LIMIT * 3 / 2);
            signal("-CONT");
        }
    });
    for (case, child) in [
        ("healthy", healthy),
        ("in_parts", in_parts),
        ("halted", halted),
    ] {
        let ended = child.wait_with_output().unwrap();
        assert_eq!(ended.status.code(), Some(0), "{case}: {}", text(&ended));
    }
}
