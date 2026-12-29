//! The mail about a run that has ended, and the reset link by mail.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::time::Duration;

use emaigrator_core::{Access, ErrorCode, JobStatus, SmtpSettings, SmtpTls, explain};
use emaigrator_testkit::{FakeSmtp, Fault, columns_holding, database, message};
use mail_parser::MessageParser;
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};
use uuid::Uuid;

use crate::{
    common::{DATE, TEST_KEY, program},
    people::Server,
    support::{ADMIN, DEST, PASSWORD, SECRET, SOURCE, TestApp},
};

const FROM: &str = "EMaigrator <noreply@example.com>";

fn smtp(port: u16, tls: SmtpTls) -> SmtpSettings {
    SmtpSettings {
        host: "localhost".into(),
        port,
        tls,
        username: None,
        password: None,
        from: FROM.into(),
        extra_ca_file: None,
    }
}

/// The admin, and one job after another.
struct Desk {
    app: TestApp,
    client: Client,
}

impl Desk {
    async fn start(port: u16, tls: SmtpTls) -> Self {
        let app = TestApp::start_with(|settings| settings.smtp = Some(smtp(port, tls))).await;
        let client = app.admin().await;
        Self { app, client }
    }

    /// From now on a mail waits for `let_go`, also after each attempt.
    async fn hold_mails(&self) {
        self.sql(
            "create function hold() returns trigger language plpgsql as
                 $$ begin new.run_at := now() + interval '1 hour'; return new; end $$;
             create trigger hold before insert or update of state on work for each row
                 when (new.kind = 'email' and new.state = 'ready') execute function hold()",
        )
        .await;
    }

    async fn let_go(&self) {
        self.sql("update work set run_at = now() where kind = 'email'")
            .await;
    }

    async fn sql(&self, statement: &str) {
        let done = sqlx::raw_sql(AssertSqlSafe(statement.to_owned()));
        done.execute(&self.app.pool).await.unwrap();
    }

    /// The first column of the first row, as text. `$job` is the id.
    async fn value(&self, job: Uuid, query: &str) -> String {
        let query = query.replace("$job", &format!("'{job}'"));
        let query = AssertSqlSafe(format!("select coalesce(v::text, '') from ({query}) t(v)"));
        let read = sqlx::query_scalar(query).fetch_optional(&self.app.pool);
        read.await.unwrap().unwrap_or_default()
    }

    /// Fails after 30 s.
    async fn until(&self, job: Uuid, query: &str, wanted: &str) {
        let wait = async {
            while self.value(job, query).await != wanted {
                sleep(Duration::from_millis(20)).await;
            }
        };
        let came = timeout(Duration::from_secs(30), wait).await;
        let work = "select json_agg(w) from work w where job_id = $job";
        let work = self.value(job, work).await;
        assert!(came.is_ok(), "{query}: not {wanted}. {work}");
    }

    /// The mail item of the last run is over.
    async fn mail_is_over(&self, job: Uuid) {
        self.until(job, ITEM, "done").await;
    }

    async fn run(&self, job: Uuid) -> JobStatus {
        let store = &self.app.state.store;
        store.start_preflight(Access::System, job).await.unwrap();
        self.until(job, STATUS, "AwaitingApproval").await;
        let approved = store.approve(Access::System, job, 1, vec![]).await;
        approved.unwrap();
        self.ended(job).await
    }

    async fn ended(&self, job: Uuid) -> JobStatus {
        let ended = "select finished_at is not null from jobs where id = $job";
        self.until(job, ended, "true").await;
        let found = self.app.state.store.job(Access::System, job).await;
        found.unwrap().status
    }

    /// Messages in the old mailbox.
    fn arrive(&self, numbers: std::ops::RangeInclusive<u32>) {
        for n in numbers {
            let id = format!("<{n}@source.com>");
            let mime = message(Some(&id), &format!("subject-canary-{n}"), "body", &[]);
            self.app.imap.append(SOURCE, "INBOX", "", DATE, &mime);
        }
    }

    /// A job whose run has just ended, as the engine leaves it: one mailbox with one folder for each `[migrated, skipped, failed]`.
    async fn over(&self, status: &str, mailboxes: &[[i32; 3]]) -> Uuid {
        let job = self.app.draft(&self.client).await;
        self.over_again(job, status, mailboxes).await;
        job
    }

    async fn over_again(&self, job: Uuid, status: &str, mailboxes: &[[i32; 3]]) {
        let mut tx = self.app.pool.begin().await.unwrap();
        for (position, [migrated, skipped, failed]) in (0..).zip(mailboxes) {
            let made = "insert into mailboxes (id, job_id, position, source_account, dest_account, status, total, migrated,
                 skipped, failed) values (gen_random_uuid(), $1, $2, $3, $4, 'Completed', $5 + $6 + $7, $5, $6, $7)";
            let made = sqlx::query(made).bind(job).bind(position);
            let made = made.bind(format!("{position}{SOURCE}"));
            let made = made.bind(format!("{position}{DEST}"));
            let made = made.bind(migrated).bind(skipped).bind(failed);
            made.execute(&mut *tx).await.unwrap();
        }
        let folders = "insert into folders (mailbox_id, source_path, native, dest_path)
             select id, '[\"Inbox\"]', 'Inbox', '[\"Inbox\"]' from mailboxes where job_id = $1 on conflict do nothing";
        let folders = sqlx::query(folders).bind(job);
        folders.execute(&mut *tx).await.unwrap();
        let ended = "update jobs set status = $2, run_no = run_no + 1, finished_at = now() where id = $1 returning run_no";
        let ended = sqlx::query_scalar(ended).bind(job).bind(status);
        let run: i32 = ended.fetch_one(&mut *tx).await.unwrap();
        let queued = sqlx::query(include_str!("../../../engine/src/sql/finish_email.sql"));
        let queued = queued.bind(job).bind(run).bind(status);
        queued.execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn get(&self, job: Uuid, path: &str) -> Value {
        let url = format!("{}/api/v1/migrations/{job}{path}", self.app.url);
        let shown = self.client.get(url).send().await.unwrap();
        shown.json().await.unwrap()
    }

    /// "Copied", "already there" and "failed" of the results page.
    async fn page(&self, job: Uuid) -> [i32; 3] {
        let shown = self.get(job, "/results").await;
        ["migrated", "skipped", "failed"]
            .map(|key| shown["counts"][key].to_string().parse().unwrap())
    }

    fn text(&self, job: Uuid, from: &str, to: &str, status: &str, counts: [i32; 3]) -> String {
        let ([copied, already, failed], url) = (counts, &self.app.url);
        let end = match status {
            "Complete" => "is complete",
            "Needs your attention" => "needs your attention",
            "Nothing was copied" => "copied nothing",
            "Failed" => "failed",
            _ => "was cancelled",
        };
        format!(
            "Your migration from {from} to {to} {end}.\n\nStatus: {status}\nCopied: {copied}\n\
             Already there: {already}\nFailed: {failed}\n\nResults and report: {url}/migrations/{job}/results\n"
        )
    }
}

/// The text of a mail that goes out after the deletion.
fn without_report(text: &str) -> String {
    text.replace("Results and report:", "Results:")
}

const STATUS: &str = "select status from jobs where id = $job";
const ITEM: &str =
    "select state from work where job_id = $job and kind = 'email' order by run_no desc";
const LAST_ERROR: &str = "select state || ' ' || last_error || ' ' || attempt from work where job_id = $job and kind = 'email'";
/// The runs whose mail was sent.
const SENT: &str = "select string_agg(run_no::text, ',' order by run_no) from job_emails where job_id = $job and sent_at is not null";

/// Recipient, subject and text, decoded.
fn read(raw: &str) -> (String, String, String) {
    let raw = raw.strip_suffix(".\r\n").unwrap();
    let mail = MessageParser::new().parse(raw.as_bytes()).unwrap();
    let to = mail.to().unwrap().first().unwrap().address().unwrap();
    let text = mail.body_text(0).unwrap().replace("\r\n", "\n");
    (to.to_owned(), mail.subject().unwrap().to_owned(), text)
}

#[tokio::test(flavor = "multi_thread")]
async fn g56_two_refusals_then_exactly_one_mail() {
    let server = FakeSmtp::start(&[451, 550]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    desk.hold_mails().await;
    let job = desk.over("Completed", &[[1, 0, 0]]).await;
    for refused in ["ready smtp:451 1", "ready smtp:550 2"] {
        desk.let_go().await;
        desk.until(job, LAST_ERROR, refused).await;
        assert_eq!(desk.value(job, SENT).await, "");
        assert_eq!(server.mails().len(), 0);
    }
    let (found, searched) = columns_holding(&desk.app.pool, FakeSmtp::REFUSAL).await;
    assert!(found.is_empty() && searched > 0, "{found:?}");
    desk.let_go().await;
    desk.mail_is_over(job).await;
    assert_eq!(desk.value(job, SENT).await, "1");
    // The round that sends a later mail does not look at this one again.
    let later = desk.over("Failed", &[[0, 0, 1]]).await;
    desk.let_go().await;
    desk.mail_is_over(later).await;
    let mails = server.mails();
    assert_eq!(mails.len(), 2);
    for (mail, job) in mails.iter().zip([job, later]) {
        assert!(read(mail).2.contains(&job.to_string()), "{mail}");
    }
    assert_eq!(server.attempts(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn g56_a_server_that_is_down_does_not_block_the_job() {
    // Taken, and nobody listens there.
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let desk = Desk::start(port, SmtpTls::None).await;
    let first = desk.app.job_ready_to_scan(&desk.client).await;
    desk.arrive(1..=2);
    assert_eq!(desk.run(first).await, JobStatus::Completed);
    let error = "select last_error from work where job_id = $job and kind = 'email'";
    desk.until(first, error, "smtp:unreachable").await;
    let second = desk.app.job_ready_to_scan(&desk.client).await;
    assert_eq!(desk.run(second).await, JobStatus::Completed);
    for job in [first, second] {
        assert_eq!(desk.value(job, SENT).await, "");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn f9_mail_holds_counts_and_a_link_and_nothing_private() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let job = desk.app.job_ready_to_scan(&desk.client).await;
    desk.arrive(1..=2);
    desk.sql("update jobs set keep_secrets_until = now() + interval '1 day'")
        .await;
    assert_eq!(desk.run(job).await, JobStatus::Completed);
    desk.mail_is_over(job).await;

    desk.hold_mails().await;
    desk.arrive(3..=7);
    let store = &desk.app.state.store;
    store.rerun(Access::System, job).await.unwrap();
    assert_eq!(desk.ended(job).await, JobStatus::Completed);
    // The fake source is no WorkMail, so it gets the name now.
    desk.sql("update connections set settings = settings || '{\"kind\": \"workMail\"}' where side = 'from'")
        .await;
    desk.let_go().await;
    desk.mail_is_over(job).await;
    let mails = server.mails();
    assert_eq!(mails.len(), 2);
    let expected = (
        ADMIN.to_owned(),
        "Your WorkMail → Microsoft 365 migration is complete".to_owned(),
        desk.text(job, "WorkMail", "Microsoft 365", "Complete", [5, 2, 0]),
    );
    assert_eq!(desk.page(job).await, [5, 2, 0]);
    assert_eq!(read(&mails[1]), expected);
    for private in [SECRET, "subject-canary", SOURCE, DEST] {
        let (_, subject, text) = read(&mails[1]);
        assert!(!format!("{}{subject}{text}", mails[1]).contains(private));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wrk_new_18_a_second_run_sends_a_second_mail() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let job = desk.app.job_ready_to_scan(&desk.client).await;
    desk.arrive(1..=2);
    desk.sql("update jobs set keep_secrets_until = now() + interval '1 day'")
        .await;
    assert_eq!(desk.run(job).await, JobStatus::Completed);
    desk.until(job, SENT, "1").await;
    desk.arrive(3..=3);
    let store = &desk.app.state.store;
    store.rerun(Access::System, job).await.unwrap();
    assert_eq!(desk.ended(job).await, JobStatus::Completed);
    desk.until(job, SENT, "1,2").await;
    let mails: Vec<_> = server.mails().iter().map(|mail| read(mail).2).collect();
    let text = |counts| desk.text(job, "IMAP", "Microsoft 365", "Complete", counts);
    assert_eq!(mails, [text([2, 0, 0]), text([1, 2, 0])]);
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_2_counts_are_for_the_whole_job() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let job = desk.over("Partial", &[[5, 2, 2], [3, 0, 1]]).await;
    desk.mail_is_over(job).await;
    let (_, subject, text) = read(&server.mails()[0]);
    assert_eq!(
        subject,
        "Your IMAP → Microsoft 365 migration needs your attention"
    );
    let expected = desk.text(
        job,
        "IMAP",
        "Microsoft 365",
        "Needs your attention",
        [8, 2, 3],
    );
    assert_eq!(text, expected);
    assert_eq!(desk.page(job).await, [8, 2, 3]);
}

/// Their copies are there, so "Failed" would send a person after mail that is not lost.
#[tokio::test(flavor = "multi_thread")]
async fn messages_to_compare_by_hand_have_their_line() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    desk.hold_mails().await;
    // This run did not get to the second one, and what an earlier run left there is in no number.
    let job = desk.over("Partial", &[[5, 0, 4], [0, 0, 0]]).await;
    desk.sql(
        "update mailboxes set started_at = now() where position = 0;
         insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no, error_code)
             select mailbox_id, id, code, 'r', 'Failed', 1, code from folders,
                 unnest(array['engine:same-message-id', 'engine:attachments-differ', 'engine:attachment-unreadable', 'graph:500']) code",
    )
    .await;
    desk.let_go().await;
    desk.mail_is_over(job).await;
    let (_, _, text) = read(&server.mails()[0]);
    assert!(
        text.contains("\nFailed: 1\nTo compare by hand: 3\n\nResults"),
        "{text}"
    );
}

/// "Delete my data" takes the codes, so nobody can tell the two kinds apart any more. The words of the page.
#[tokio::test(flavor = "multi_thread")]
async fn after_the_deletion_the_mail_does_not_call_all_of_them_failed() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    desk.hold_mails().await;
    for (mode, deleted_at, failed, line) in [
        ("reconcile", "now()", 2, "\nFailed or to compare: 2\n"),
        ("reconcile", "now()", 0, "\nFailed: 0\n"),
        ("reconcile", "null", 2, "\nFailed: 2\n"),
        // A copy has nothing to compare.
        ("migrate", "now()", 2, "\nFailed: 2\n"),
    ] {
        let job = desk.over("Partial", &[[5, 0, failed]]).await;
        desk.sql(&format!(
            "update jobs set mode = '{mode}', data_deleted_at = {deleted_at} where id = '{job}'"
        ))
        .await;
        desk.let_go().await;
        desk.mail_is_over(job).await;
        let (_, _, text) = read(server.mails().last().unwrap());
        assert!(text.contains(line), "{mode} {deleted_at} {failed}: {text}");
    }
}

/// "Complete" alone would let a person delete the old mailbox with the new mail in it.
#[tokio::test(flavor = "multi_thread")]
async fn new_mail_at_the_source_has_its_line() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let job = desk.app.draft(&desk.client).await;
    desk.hold_mails().await;
    desk.over_again(job, "Completed", &[[5, 2, 0], [3, 0, 0], [1, 0, 0]])
        .await;
    desk.sql("update mailboxes set error_code = 'engine:source-changed' where position < 2")
        .await;
    desk.let_go().await;
    desk.mail_is_over(job).await;
    let (_, subject, text) = read(&server.mails()[0]);
    assert_eq!(
        subject,
        "Your IMAP → Microsoft 365 migration needs your attention"
    );
    let rule = explain(&ErrorCode::new("engine:source-changed")).unwrap();
    let line = format!("Failed: 0\n{} {}\n\n", rule.diagnosis, rule.suggestion);
    // The mail knows only that it was one of these, or more.
    let of_three = line.replace(
        "The old mailbox changed",
        "At least one old mailbox changed",
    );
    assert_ne!(line, of_three);
    let expected = desk.text(
        job,
        "IMAP",
        "Microsoft 365",
        "Needs your attention",
        [9, 2, 0],
    );
    assert_eq!(text, expected.replace("Failed: 0\n\n", &of_three));

    // It comes for each end of a run, and another code of a mailbox has no line.
    // Without the records there is no other run, and no report.
    let after_deletion = format!(
        "Failed: 0\n{} The records of this migration were deleted, so it cannot run again. Start a new migration to copy the new mail.\n\n",
        rule.diagnosis
    );
    let codes = [
        ("engine:source-changed", line.as_str(), false),
        ("engine:not-checked", "Failed: 0\n\n", false),
        ("engine:source-changed", after_deletion.as_str(), true),
    ];
    for (nr, (code, line, is_deleted)) in (1..).zip(codes) {
        let other = desk.app.draft(&desk.client).await;
        desk.over_again(other, "Partial", &[[1, 0, 0]]).await;
        desk.sql(&format!(
            "update mailboxes set error_code = '{code}' where job_id = '{other}'"
        ))
        .await;
        if is_deleted {
            desk.sql(&format!(
                "update jobs set data_deleted_at = now() where id = '{other}'"
            ))
            .await;
        }
        desk.let_go().await;
        desk.mail_is_over(other).await;
        let mut expected = desk.text(
            other,
            "IMAP",
            "Microsoft 365",
            "Needs your attention",
            [1, 0, 0],
        );
        if is_deleted {
            expected = without_report(&expected);
        }
        assert_eq!(
            read(&server.mails()[nr]).2,
            expected.replace("Failed: 0\n\n", line)
        );
    }
}

/// As on the page. The filters of the job fit no folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_without_any_folder_copied_nothing() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let subject = |n: usize| read(&server.mails()[n]).1;
    let nothing = "Your IMAP → Microsoft 365 migration copied nothing";
    let complete = "Your IMAP → Microsoft 365 migration is complete";
    let mut mails = 0;
    desk.hold_mails().await;
    let deleted = "delete from folders; update jobs set data_deleted_at = now()";
    // `second`: `[migrated, skipped, failed]` of the second of the two mailboxes.
    for (change, second, status, expected, word) in [
        (
            "delete from folders",
            [0; 3],
            "Completed",
            nothing,
            "Nothing was copied",
        ),
        // One mailbox of two has a folder.
        (
            "delete from folders where mailbox_id in (select id from mailboxes where position = 1)",
            [0; 3],
            "Completed",
            complete,
            "Complete",
        ),
        // Deleted before the mail went out: only the numbers can still tell.
        (deleted, [0; 3], "Completed", nothing, "Nothing was copied"),
        (deleted, [2, 0, 0], "Completed", complete, "Complete"),
        // A complete copy can be of nothing but mail that was there.
        (deleted, [0, 2, 0], "Completed", complete, "Complete"),
        (
            "delete from folders",
            [0; 3],
            "Failed",
            "Your IMAP → Microsoft 365 migration failed",
            "Failed",
        ),
    ] {
        let job = desk.over(status, &[[0; 3], second]).await;
        desk.sql(change).await;
        desk.let_go().await;
        desk.mail_is_over(job).await;
        assert_eq!(subject(mails), expected, "{change} {second:?}");
        let mut text = desk.text(job, "IMAP", "Microsoft 365", word, second);
        if change == deleted {
            text = without_report(&text);
        }
        assert_eq!(read(&server.mails()[mails]).2, text);
        mails += 1;
    }
}

/// The run is good: the source holds nothing that the destination does not have.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_only_message_vanished_ends_completed_with_0_of_0() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let job = desk.app.job_ready_to_scan(&desk.client).await;
    desk.arrive(1..=1);
    let open = "UID FETCH 101 (UID FLAGS BODY.PEEK[])";
    let imap = &desk.app.imap;
    imap.fault(open, 1, Fault::Delay(Duration::from_secs(5)));
    let vanishes = async {
        while !imap.commands().iter().any(|asked| asked == open) {
            sleep(Duration::from_millis(10)).await;
        }
        // The mailbox is empty from now on.
        imap.add_user(SOURCE, SECRET);
    };
    let (status, ()) = tokio::join!(desk.run(job), vanishes);
    assert_eq!(status, JobStatus::Completed);
    let shown = desk.get(job, "/results").await;
    let none = json!({ "total": 0, "migrated": 0, "skipped": 0, "failed": 0 });
    assert_eq!((&shown["counts"], &shown["matched"]), (&none, &json!(true)));
    assert_eq!(desk.get(job, "").await["progress"]["percent"], 0.0);
    let log = desk.get(job, "/audit").await;
    let error = &log["items"][0]["error"];
    assert_eq!(error["code"], "SOURCE_MESSAGE_GONE");
    assert_eq!(log["items"][0]["status"], "Skipped");
    desk.mail_is_over(job).await;
    let (_, subject, text) = read(&server.mails()[0]);
    assert_eq!(subject, "Your IMAP → Microsoft 365 migration is complete");
    let expected = desk.text(job, "IMAP", "Microsoft 365", "Complete", [0; 3]);
    assert_eq!(text, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_end_and_each_provider_has_its_words() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    for (status, word, end) in [
        ("Failed", "Failed", "failed"),
        ("Cancelled", "Cancelled", "was cancelled"),
        ("Completed", "Complete", "is complete"),
    ] {
        let job = desk.app.draft(&desk.client).await;
        // The mail of a reconcile is the same one.
        desk.sql(
            "update jobs set from_provider = 'gmail', to_provider = 'gmail', mode = 'reconcile'",
        )
        .await;
        desk.over_again(job, status, &[[4, 0, 0]]).await;
        desk.mail_is_over(job).await;
        let (to, subject, text) = read(server.mails().last().unwrap());
        assert_eq!(to, ADMIN);
        assert_eq!(subject, format!("Your Google → Google migration {end}"));
        assert_eq!(text, desk.text(job, "Google", "Google", word, [4, 0, 0]));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_source_is_called_workmail() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let job = desk.app.job_ready_to_scan(&desk.client).await;
    desk.sql(
        "update connections set settings = settings || '{\"kind\": \"workMail\"}' where side = 'from';
         update jobs set to_provider = 'imap'; delete from mailboxes",
    )
    .await;
    desk.over_again(job, "Completed", &[[1, 0, 0]]).await;
    desk.mail_is_over(job).await;
    let (_, subject, _) = read(&server.mails()[0]);
    assert_eq!(subject, "Your WorkMail → IMAP migration is complete");
}

/// The counts of the first run are gone, and the second one sends its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_mail_that_waits_while_the_next_run_begins_is_dropped() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    desk.hold_mails().await;
    let job = desk.over("Completed", &[[1, 0, 0]]).await;
    desk.sql("update jobs set status = 'Running', run_no = 2")
        .await;
    desk.let_go().await;
    desk.mail_is_over(job).await;
    assert_eq!(server.attempts(), 0);
    desk.sql("update jobs set status = 'Partial', run_no = 1; delete from mailboxes")
        .await;
    desk.over_again(job, "Completed", &[[2, 0, 0]]).await;
    desk.let_go().await;
    desk.mail_is_over(job).await;
    assert_eq!(desk.value(job, SENT).await, "2");
    assert_eq!(server.mails().len(), 1);
    assert!(server.mails()[0].contains("Copied: 2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_mail_that_has_a_reader_and_is_not_sent_yet_goes_out() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    desk.hold_mails().await;
    // From the command line, or its user was deleted.
    let nobodys = desk.over("Completed", &[[1, 0, 0]]).await;
    desk.sql("update jobs set created_by = null").await;
    let written = desk.over("Completed", &[[2, 0, 0]]).await;
    desk.sql("update job_emails set sent_at = now() where job_id = (select id from jobs where created_by is not null)")
        .await;
    let deleted = desk.over("Completed", &[[3, 1, 0]]).await;
    let mut tx = desk.app.pool.begin().await.unwrap();
    let delete = sqlx::query(include_str!("../../../engine/src/sql/delete_data.sql"));
    delete.bind(deleted).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    desk.let_go().await;
    for job in [nobodys, written, deleted] {
        desk.mail_is_over(job).await;
    }
    assert_eq!(desk.value(nobodys, SENT).await, "");
    assert_eq!(server.attempts(), 1);
    let expected = desk.text(deleted, "IMAP", "Microsoft 365", "Complete", [3, 1, 0]);
    assert_eq!(read(&server.mails()[0]).2, without_report(&expected));
}

#[tokio::test(flavor = "multi_thread")]
async fn starttls_is_never_skipped() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::StartTls).await;
    let job = desk.over("Completed", &[[1, 0, 0]]).await;
    let error = "select last_error from work where job_id = $job and kind = 'email'";
    desk.until(job, error, "smtp:starttls").await;
    assert_eq!(server.mails().len(), 0);
    assert_eq!(desk.value(job, SENT).await, "");
}

impl Desk {
    /// The answer to a request for a reset link. It must not wait for the mail server.
    async fn ask_reset(&self, email: &str) -> (u16, String) {
        let url = format!("{}/api/v1/auth/reset-request", self.app.url);
        let asked = self.app.client().post(url).json(&json!({ "email": email }));
        let answer = timeout(Duration::from_secs(20), asked.send()).await;
        let answer = answer.unwrap().unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reset_link_goes_by_mail_when_smtp_is_set() {
    let server = FakeSmtp::start(&[]).await;
    let desk = Desk::start(server.port(), SmtpTls::None).await;
    let unknown = desk.ask_reset("nobody@example.com").await;
    assert_eq!(unknown, (202, String::new()));
    assert_eq!(desk.ask_reset("ADMIN@example.com").await, unknown);
    let wait = async {
        while server.mails().is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(Duration::from_secs(20), wait).await.unwrap();
    // The first request came before, and its work would be done by now.
    assert_eq!(server.attempts(), 1);
    let (to, subject, text) = read(&server.mails()[0]);
    // As stored, not as typed.
    assert_eq!(to, ADMIN);
    assert_eq!(subject, "Reset your EMaigrator password");
    assert!(text.contains("within one hour"), "{text}");
    let start = format!("{}/reset#code=", desk.app.url);
    let link = text.lines().find_map(|line| line.strip_prefix(&start));
    let body = json!({ "code": link.unwrap(), "password": "another battery staple" });
    let url = format!("{}/api/v1/auth/reset", desk.app.url);
    let reset = desk.app.client().post(url).json(&body).send().await;
    assert_eq!(reset.unwrap().status(), 204);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_mail_server_does_not_show_who_has_an_account() {
    // Takes every connection and never says a word.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let desk = Desk::start(listener.local_addr().unwrap().port(), SmtpTls::None).await;
    let known = desk.ask_reset(ADMIN).await;
    let connection = timeout(Duration::from_secs(20), listener.accept());
    let _open = connection.await.unwrap().unwrap();
    // Also while the mail for the known address is on its way.
    for email in ["nobody@example.com", ADMIN] {
        assert_eq!(desk.ask_reset(email).await, known);
    }
    assert_eq!(known, (202, String::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_served_program_with_a_mail_server_logs_no_reset_link() {
    let smtp = FakeSmtp::start(&[550, 0]).await;
    let smtp_port = smtp.port().to_string();
    let pool = database().await;
    let env = [
        ("EMAIGRATOR_SMTP__HOST", "localhost"),
        ("EMAIGRATOR_SMTP__PORT", smtp_port.as_str()),
        ("EMAIGRATOR_SMTP__TLS", "none"),
        ("EMAIGRATOR_SMTP__FROM", FROM),
    ];
    let server = Server::start(&pool, &env).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let post = async |path: &str, body: serde_json::Value| {
        let url = format!("{}/api/v1/auth/{path}", server.url);
        let answer = client.post(url).json(&body).send().await.unwrap();
        answer.status().as_u16()
    };
    let text = server.text();
    let setup = text
        .lines()
        .find_map(|line| line.strip_prefix("Setup link: "));
    let setup = setup.unwrap().split_once("#setup=").unwrap().1;
    let admin = json!({ "code": setup, "email": ADMIN, "password": PASSWORD });
    assert_eq!(post("register", admin).await, 201);

    let until = async |what: &str, done: &(dyn Fn() -> bool + Sync)| {
        let wait = async {
            while !done() {
                sleep(Duration::from_millis(20)).await;
            }
        };
        let came = timeout(Duration::from_secs(20), wait).await;
        assert!(came.is_ok(), "{what}: {}", server.text());
    };
    let ask = json!({ "email": ADMIN });
    assert_eq!(post("reset-request", ask.clone()).await, 202);
    until("the refusal", &|| server.text().contains("smtp:550")).await;
    // The link that nobody got does not count. The next one is taken without an answer, so it may have arrived.
    assert_eq!(post("reset-request", ask).await, 202);
    until("no answer", &|| server.text().contains("smtp:no-answer")).await;
    let (_, _, mail) = read(&smtp.mails()[0]);
    let code = mail.split_once("#code=").unwrap().1.lines().next().unwrap();
    let log = server.text();
    for private in ["Reset link", "reset#code", code, ADMIN, FakeSmtp::REFUSAL] {
        assert!(!log.contains(private), "{private}: {log}");
    }
    let body = json!({ "code": code, "password": "another battery staple" });
    assert_eq!(post("reset", body).await, 204);
}

/// Before the database is asked for: there is none.
#[test]
fn a_mail_setting_that_cannot_work_stops_the_start() {
    let file = std::env::temp_dir().join(format!("emaigrator-no-ca-{}.pem", Uuid::now_v7()));
    std::fs::write(&file, "file-canary").unwrap();
    let mut env = [
        ("EMAIGRATOR_LISTEN", "127.0.0.1:0"),
        ("EMAIGRATOR_DATABASE__URL", "postgres://localhost:1/none"),
        ("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY),
        ("EMAIGRATOR_SMTP__HOST", "localhost"),
        ("EMAIGRATOR_SMTP__PORT", "25"),
        ("EMAIGRATOR_SMTP__FROM", "sender-canary"),
        ("EMAIGRATOR_SMTP__EXTRA_CA_FILE", file.to_str().unwrap()),
    ];
    let ended = program(&std::env::temp_dir(), &["serve"], &env).exits(7);
    assert!(ended.err.contains("smtp.from: "), "{}", ended.err);
    assert!(!ended.err.contains("sender-canary"), "{}", ended.err);
    env[5].1 = FROM;
    for (place, key, value) in [
        (3, "smtp.host: ", "smtp://host-canary"),
        (4, "smtp.port: ", "0"),
    ] {
        let mut env = env;
        env[place].1 = value;
        let ended = program(&std::env::temp_dir(), &["serve"], &env).exits(7);
        assert!(ended.err.contains(key), "{}", ended.err);
        assert!(!ended.err.contains("host-canary"), "{}", ended.err);
    }
    let ended = program(&std::env::temp_dir(), &["serve"], &env).exits(7);
    std::fs::remove_file(&file).unwrap();
    let expected = "ERROR: smtp.extra_ca_file: cannot be read as a file of certificates\n";
    assert_eq!(ended.err, expected);
}
