//! Every row of the ledger. Never a subject: the file leaves the server.

use std::io::{self, Write};

use emaigrator_core::{Access, ErrorCode};
use emaigrator_engine::{AuditFilter, AuditRow, Page, Store, StoreError};
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

const HEADER: [&str; 7] = [
    "messageId",
    "date",
    "sourceFolder",
    "destFolder",
    "status",
    "errorCode",
    "size",
];
/// The largest page that `audit` gives.
const PAGE: u16 = 500;

#[derive(thiserror::Error, Debug)]
pub enum ReportError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the report cannot be written: {0}")]
    Write(#[from] io::Error),
}

impl From<csv::Error> for ReportError {
    fn from(error: csv::Error) -> Self {
        Self::Write(error.into())
    }
}

/// Writes page by page, so a large job needs little memory. Nothing is written for a job that is not there.
pub async fn ledger(
    store: &Store,
    access: Access,
    job: Uuid,
    out: &mut (dyn Write + Send),
) -> Result<(), ReportError> {
    let mut lines = csv::Writer::from_writer(out);
    let mut after = None;
    loop {
        let limit = Some(PAGE);
        let first = after.is_none();
        let page = Page { after, limit };
        let rows = store
            .audit(access, job, AuditFilter::default(), page)
            .await?;
        if first {
            lines.write_record(HEADER)?;
        }
        for row in &rows {
            lines.write_record(record(row))?;
        }
        lines.flush()?;
        match rows.last() {
            Some(last) if rows.len() == usize::from(PAGE) => after = Some(last.id.to_string()),
            _ => return Ok(()),
        }
    }
}

fn record(row: &AuditRow) -> [String; 7] {
    // A year that RFC 3339 cannot write leaves the field empty.
    let date = row.date.and_then(|date| date.format(&Rfc3339).ok());
    let code = row.error_code.as_ref().map(ErrorCode::as_str);
    [
        row.message_id.clone().unwrap_or_default(),
        date.unwrap_or_default(),
        row.source.segments().join("/"),
        row.dest.segments().join("/"),
        row.status.to_owned(),
        code.unwrap_or_default().to_owned(),
        row.size.map_or_else(String::new, |size| size.to_string()),
    ]
}
