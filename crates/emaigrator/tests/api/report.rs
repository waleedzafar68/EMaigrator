//! The verification report as a person downloads it.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::time::{Duration, Instant};

use emaigrator_core::Access;
use futures_util::future::join_all;
use serde_json::json;
use tokio::time::sleep;

use crate::{
    control::{Desk, ready},
    support::{SOURCE, TestApp},
};

struct File {
    status: u16,
    kind: String,
    name: String,
    bytes: Vec<u8>,
}

impl File {
    fn text(&self) -> &str {
        let text = str::from_utf8(&self.bytes).unwrap();
        text.strip_prefix('\u{feff}').unwrap()
    }
}

impl Desk<'_> {
    async fn report(&self, query: &str) -> File {
        let url = format!(
            "{}/api/v1/migrations/{}/report{query}",
            self.app.url, self.id
        );
        let answer = self.client.get(url).send().await.unwrap();
        let head = |name: &str| {
            let value = answer.headers().get(name);
            value.map_or_else(String::new, |value| value.to_str().unwrap().to_owned())
        };
        assert_eq!(head("cache-control"), "no-store");
        assert_eq!(head("x-content-type-options"), "nosniff");
        File {
            status: answer.status().as_u16(),
            kind: head("content-type"),
            name: head("content-disposition"),
            bytes: answer.bytes().await.unwrap().into(),
        }
    }
}

/// Two mailboxes at the same time, each with one folder. One message of the second is not at the destination any more.
async fn ended(app: &TestApp) -> Desk<'_> {
    let desk = ready(app).await;
    desk.sql(
        "update mailboxes set status = 'Completed', total = 3, migrated = 3,
             started_at = '2027-01-31 08:00Z', finished_at = '2027-01-31 08:01Z' where job_id = $job;
         insert into mailboxes (id, job_id, position, source_account, dest_account, status, started_at, finished_at, total, migrated, skipped, failed)
             values (gen_random_uuid(), $job, 2, 'b@old.example.com', 'b@new.example.com', 'Partial',
                 '2027-01-31 08:00:30Z', '2027-01-31 08:01:30Z', 5, 2, 2, 1);
         insert into folders (mailbox_id, source_path, native, dest_path, verified_run, verified_at, source_count, dest_found, dest_missing)
             select id, '[\"Inbox\"]', 'Inbox', '[\"Inbox\"]', 1, '2027-01-31 08:01Z', 3, 3, 0 from mailboxes where position = 1;
         insert into folders (mailbox_id, source_path, native, dest_path, verified_run, verified_at, source_count, dest_found, dest_missing)
             select id, '[\"=1+1\", \"a\"]', 'x', '[\"Post\"]', 1, '2027-01-31 08:01:20Z', 5, 3, 1 from mailboxes where position = 2;
         insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no)
             select f.mailbox_id, f.id, 'k' || n, 'r', s, 1
             from folders f join mailboxes m on m.id = f.mailbox_id
             join (values (1, 1, 'Migrated'), (1, 2, 'Migrated'), (1, 3, 'Migrated'), (2, 1, 'Migrated'), (2, 2, 'Migrated'),
                 (2, 3, 'Skipped'), (2, 4, 'Skipped'), (2, 5, 'Failed')) as v (position, n, s) on v.position = m.position;
         update mailboxes set enumerated_run = 1 where job_id = $job;
         update jobs set status = 'Partial', run_no = 1, started_at = '2027-01-31 08:00Z', finished_at = '2027-01-31 08:01:31Z'
             where id = $job",
    )
    .await;
    desk
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_18_report_and_results_agree() {
    let app = TestApp::start().await;
    let desk = ended(&app).await;
    let id = desk.id;
    let shown = desk.get("/results").await.is(200);
    assert_eq!(shown["durationSeconds"], 90);
    assert_eq!(shown["matched"], json!(false));

    let csv = desk.report("").await;
    assert_eq!(csv.status, 200, "{}", csv.text());
    assert_eq!(csv.kind, "text/csv; charset=utf-8");
    let name = format!("attachment; filename=\"emaigrator-report-{id}.csv\"");
    assert_eq!(csv.name, name);
    let text = csv.text();
    let lines: Vec<_> = text.split("\r\n").collect();
    for line in [
        &format!("Migration,{id}"),
        "From,IMAP",
        "To,Microsoft 365",
        "Result,Not complete: 1 message could not be copied and 1 is missing at the destination.",
        ",Keep the old mailboxes for now.",
        ",\"The results page in the program names the next step. After the next run, make a new report.\"",
        ",The missing message is in row 2.",
        ",1 of 2 mailboxes needs a look:",
        ",\"b@old.example.com: 1 message could not be copied, 1 message is missing at the destination\"",
        "Status in the program,Needs your attention",
        "Duration (min),1.5",
        "Run,1 of this migration (Copy)",
        "Started (UTC),2027-01-31 08:00",
        "Finished (UTC),2027-01-31 08:01:31",
        &format!("Inbox,3,0,0,{SOURCE} to alice@dest.com,Inbox,3,3,0,1,compared,0"),
        "\"'=1+1/a\",2,2,1,b@old.example.com to b@new.example.com,Post,5,3,1,2,compared,0",
    ] {
        assert!(lines.contains(&line), "{line}: {text}");
    }
    assert!(text.contains("\r\n,Checked on 31 January 2027 at 08:01 UTC."));
    // Only while the log is there.
    desk.sql("update jobs set finished_at = now() where id = $job")
        .await;
    let early = desk.report("").await;
    let failed = ",The failed message is in row 2.";
    let log = " The message log in the program lists it until the next run, at most until ";
    // With a comma in it, the field stands in quotes.
    let sentence = format!("{failed}{log}").replacen(',', ",\"", 1);
    assert!(early.text().contains(&sentence), "{}", early.text());
    desk.sql("update jobs set finished_at = now() - interval '3 years' where id = $job")
        .await;
    let late = desk.report("").await;
    assert!(
        late.text().contains(&format!("{failed}\r\n")),
        "{}",
        late.text()
    );
    desk.sql("update jobs set finished_at = '2027-01-31 08:01:31Z' where id = $job")
        .await;
    let live = |key: &str| {
        let rows = shown["folders"].as_array().unwrap().iter();
        rows.map(|row| row[key].as_i64().unwrap()).sum::<i64>()
    };
    let counts = &shown["counts"];
    let totals = format!(
        "TOTAL,{},{},{},,,{},{},{},,,{}",
        counts["migrated"],
        counts["skipped"],
        counts["failed"],
        live("sourceCount"),
        live("destFound"),
        live("destMissing"),
        live("toCompare")
    );
    assert_eq!(totals, "TOTAL,5,2,1,,,8,6,1,,,0");
    assert!(lines.contains(&totals.as_str()), "{text}");
    for query in ["?format=CSV", "?format=csv"] {
        assert_eq!(desk.report(query).await.bytes, csv.bytes, "{query}");
    }

    for query in ["?format=pdf", "?format=PDF"] {
        let pdf = desk.report(query).await;
        assert_eq!(pdf.status, 200);
        assert_eq!(pdf.kind, "application/pdf");
        let name = format!("attachment; filename=\"emaigrator-report-{id}.pdf\"");
        assert_eq!(pdf.name, name);
        assert_eq!(pdf.bytes[..5], *b"%PDF-");
    }
    for query in ["xml", "", "%00"] {
        let answer = desk.get(&format!("/report?format={query}")).await;
        answer.refused(400, "INVALID_FORMAT");
    }
    desk.get("/report?formt=pdf").await.is(400);

    desk.sql(&format!(
        "update connections set settings = '{{\"kind\": \"workMail\", \"region\": \"eu-west-1\", \"account\": \"{SOURCE}\"}}'
             where side = 'from'"
    ))
    .await;
    let csv = desk.report("").await;
    assert!(csv.text().contains("\r\nFrom,WorkMail\r\n"));

    // New mail at the source is no error, but the page asks for a decision.
    desk.sql(
        "update jobs set status = 'Completed' where id = $job;
         update mailboxes set status = 'Completed', failed = 0, error_code = 'engine:source-changed' where position = 2",
    )
    .await;
    let csv = desk.report("").await;
    let status = "\r\nStatus in the program,Needs your attention\r\n";
    assert!(csv.text().contains(status));
}

/// Nobody signs numbers that still move.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_run_that_has_ended_has_a_report() {
    let app = TestApp::start().await;
    let desk = ended(&app).await;
    let paths = ["/report", "/report?format=pdf"];
    for (status, has_report) in [
        ("Draft", false),
        ("PreFlight", false),
        ("AwaitingApproval", false),
        ("Running", false),
        ("Paused", false),
        ("Completed", true),
        ("Partial", true),
        ("Failed", true),
        ("Cancelled", true),
    ] {
        desk.sql(&format!(
            "update jobs set status = '{status}' where id = $job"
        ))
        .await;
        for path in paths {
            let answer = desk.get(path).await;
            if has_report {
                answer.is(200);
            } else {
                assert_eq!(answer.refused(409, "INVALID_STATE")["status"], status);
            }
        }
    }
    // Cancelled before its first run.
    desk.sql("update jobs set run_no = 0 where id = $job").await;
    for path in paths {
        desk.get(path).await.refused(409, "INVALID_STATE");
    }

    desk.sql("update jobs set run_no = 1 where id = $job").await;
    let store = &app.state.store;
    store.delete_data(Access::System, desk.id).await.unwrap();
    for path in paths {
        desk.get(path).await.refused(409, "DATA_DELETED");
    }
    let client = app.client();
    let desk = Desk { client, ..desk };
    for path in paths {
        desk.get(path).await.refused(401, "UNAUTHENTICATED");
    }
}

/// Who waits for a turn must not hold the numbers of a large job.
#[tokio::test(flavor = "multi_thread")]
async fn one_report_is_read_and_made_at_a_time() {
    let app = TestApp::start().await;
    let desk = ended(&app).await;
    // Each sign-in counts. The new date is thrown away, so the next one counts too.
    desk.sql(
        "update sessions set last_seen_at = now() - interval '2 minutes';
         create sequence came;
         create function came() returns trigger language plpgsql as
             $f$ begin perform nextval('came'); return null; end $f$;
         create trigger came before update on sessions for each row execute function came()",
    )
    .await;
    let mut holder = app.pool.begin().await.unwrap();
    let lock = "lock table folders in access exclusive mode";
    sqlx::query(lock).execute(&mut *holder).await.unwrap();
    let asked = ["", "?format=pdf", "", "?format=pdf", ""].map(|query| desk.report(query));
    let release = async {
        // All five are signed in, no statement runs, and one report waits for its numbers.
        let state = "select (select last_value from came) || ' ' || count(*) filter (where wait_event_type is distinct from 'Lock')
                         || ' ' || count(*) filter (where query like '-- prepare results%')
                     from pg_stat_activity where datname = current_database() and state = 'active' and query like '-- prepare%'";
        let since = Instant::now();
        loop {
            let now = desk.value(state).await;
            if now == "5 0 1" {
                break;
            }
            assert!(since.elapsed() < Duration::from_secs(20), "{now}");
            sleep(Duration::from_millis(10)).await;
        }
        // These need no turn.
        desk.get("/report?format=xml").await.is(400);
        let client = app.second_tenant().await;
        let stranger = Desk {
            client,
            ..desk.clone()
        };
        stranger.get("/report").await.refused(404, "NOT_FOUND");
        // A new run begins while four of them wait.
        desk.sql("update jobs set status = 'Running' where id = $job")
            .await;
        holder.rollback().await.unwrap();
    };
    let (answers, ()) = tokio::join!(join_all(asked), release);
    let mut answers: Vec<_> = answers.iter().map(|answer| answer.status).collect();
    answers.sort_unstable();
    assert_eq!(answers, [200, 409, 409, 409, 409]);
}
