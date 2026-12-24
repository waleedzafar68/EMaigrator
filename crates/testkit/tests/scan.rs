//! The scan itself: it must find a marker wherever a column can hold text.

use emaigrator_testkit::{columns_holding, database};

#[tokio::test]
async fn core_new_18_scan_finds_a_marker_in_bytea_text_and_json() {
    let pool = database().await;
    sqlx::raw_sql(
        "create table t (a text, b jsonb, c bytea, d bytea);
         insert into t values ('x body-canary-7319 x', '{\"k\": \"body-canary-7319\"}',
             convert_to('x body-canary-7319 x', 'UTF8'), 'nothing')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (found, read) = columns_holding(&pool, "body-canary-7319").await;
    assert_eq!(found, ["t.a", "t.b", "t.c"]);
    assert_eq!(read, 4);
}
