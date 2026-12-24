//! The counters of the engine (G-47). The command line puts them on a page, where each dot of a name
//! is an underscore.

/// A row is now `Migrated`.
pub(crate) fn migrated() {
    ::metrics::counter!("emaigrator.messages.migrated").increment(1);
}

/// A row is now `Failed`.
pub(crate) fn parked() {
    ::metrics::counter!("emaigrator.dlq.parked").increment(1);
}

/// A server asked for a wait.
pub(crate) fn throttled() {
    ::metrics::counter!("emaigrator.ratelimit.429").increment(1);
}

/// A message without a Message-ID is written again, and no draft of it is known (R-25).
pub(crate) fn possible_duplicate() {
    ::metrics::counter!("emaigrator.messages.possible_duplicate").increment(1);
}
