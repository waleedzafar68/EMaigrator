//! The scan itself: it must find a marker wherever a column can hold text.

use emaigrator_testkit::{columns_holding, database};

#[tokio::test]
async fn core_new_18_scan_finds_a_marker_in_bytea_text_and_json() {
    let pool = database().await;
    sqlx::raw_sql(
        "create table t (a text, b jsonb, c bytea, d bytea);
         insert into t values ('x body-canary-7319 x', '{\"k\": \"body-canary-7319\"}',
             convert_to('x body-canary-7319 x', 'UTF8'), 'nothing');
         create table \"T 2\" (\"A b\" text[], e character varying);
         insert into \"T 2\" values (array['body-canary-7319'], 'body-canary-7319')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (found, read) = columns_holding(&pool, "body-canary-7319").await;
    assert_eq!(found, ["T 2.A b", "T 2.e", "t.a", "t.b", "t.c"]);
    assert_eq!(read, 6);
}

#[tokio::test]
#[should_panic = "t.a has the type tsvector, which the scan does not know"]
async fn core_new_18_scan_fails_on_a_type_it_does_not_search() {
    let pool = database().await;
    sqlx::raw_sql("create table t (a tsvector)")
        .execute(&pool)
        .await
        .unwrap();
    columns_holding(&pool, "body-canary-7319").await;
}
