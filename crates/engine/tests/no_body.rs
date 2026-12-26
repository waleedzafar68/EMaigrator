//! No byte of a message body or of an attachment reaches a table (CORE-69).

mod common;

use common::{Fake, awaiting, db, msg, ready, run_to_end, scope};
use emaigrator_core::{ErrorClass, ErrorCode, JobStatus, MailError};
use emaigrator_engine::Scope;
use emaigrator_testkit::{columns_holding, message};

const BODY: &str = "body-canary-7319";
const OLD: &str = "a@old.example.com";
const NEW: &str = "x@new.example.com";

fn error(class: ErrorClass) -> MailError {
    MailError {
        class,
        code: ErrorCode::new("imap:command-no"),
    }
}

#[tokio::test]
async fn no_column_holds_a_message_body() {
    let (db, fake) = (db().await, Fake::new());
    let messages = (1..=12).map(|n| {
        let mut msg = msg(n);
        let id = format!("<m{n}@example.com>");
        msg.subject = format!("subject-canary-{n}");
        let raw = message(Some(&id), &msg.subject, BODY, &[("a.bin", 64)]);
        // The attachment is a run of `x`: the marker takes the place of sixteen of them.
        let raw = String::from_utf8(raw)
            .unwrap()
            .replace("xxxxxxxxxxxxxxxx", BODY);
        assert_eq!(raw.matches(BODY).count(), 5, "body and attachment");
        msg.raw = raw.into_bytes();
        msg.size = Some(msg.raw.len() as u64);
        msg
    });
    fake.put(OLD, &["Inbox"], messages.collect());
    fake.fail("write 3", 1, error(ErrorClass::Rejected));
    let throttled = ErrorClass::Throttled { retry_after: None };
    fake.fail("write 5", 1, error(throttled));

    let job = ready(&db, &[(OLD, NEW)]).await;
    let stored = Scope {
        store_subjects: true,
        ..scope(&[(OLD, NEW)])
    };
    db.store.set_scope(db.me, job, stored).await.unwrap();
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    assert_eq!(fake.mail_in(NEW, &["Inbox"]).len(), 11);

    let (found, read) = columns_holding(&db.pool, BODY).await;
    assert_eq!(found, Vec::<String>::new());
    assert!(read >= 50, "{read} columns");
    // The control: what is stored is found.
    let (found, _) = columns_holding(&db.pool, "subject-canary-7").await;
    assert_eq!(found, ["ledger.subject"]);
}
