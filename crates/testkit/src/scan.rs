//! Looks for a marker in every column that can hold text (CORE-69). The columns come from the
//! catalogue, so a new one is read without a change here.

use sqlx::{AssertSqlSafe, PgPool};

/// Every text, json and bytea column of every table. Returns the columns that hold the marker, as
/// `table.column`, and how many were read. A marker is letters, digits and hyphens only, so that
/// JSON does not escape it.
///
/// # Panics
/// When the database does not answer, and at a column of a type that is neither searched nor known to hold no words: a
/// test must not pass by not looking.
#[expect(clippy::expect_used, reason = "a test helper")]
pub async fn columns_holding(pool: &PgPool, marker: &str) -> (Vec<String>, usize) {
    let columns: Vec<(String, String, String, String)> = sqlx::query_as(
        "select table_name || '.' || column_name, format('%I', table_name),
             case when data_type = 'bytea'
                 then format('position(convert_to($1, ''UTF8'') in %I) > 0', column_name)
                 else format('position($1 in %I::text) > 0', column_name)
             end, data_type::text
         from information_schema.columns
         where table_schema = 'public' and data_type not in
             ('uuid', 'smallint', 'integer', 'bigint', 'boolean', 'timestamp with time zone')
         order by table_name, ordinal_position",
    )
    .fetch_all(pool)
    .await
    .expect("the columns of the database");
    let mut found = Vec::new();
    for (name, table, holds, kind) in &columns {
        assert!(
            [
                "text",
                "character varying",
                "character",
                "json",
                "jsonb",
                "ARRAY",
                "bytea"
            ]
            .contains(&kind.as_str()),
            "{name} has the type {kind}, which the scan does not know"
        );
        let query = format!("select exists (select from public.{table} where {holds})");
        let is_there: bool = sqlx::query_scalar(AssertSqlSafe(query))
            .bind(marker)
            .fetch_one(pool)
            .await
            .expect("a column that can be searched");
        if is_there {
            found.push(name.clone());
        }
    }
    (found, columns.len())
}
