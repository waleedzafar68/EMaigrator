//! The counters of the engine (G-47). The command line puts them on a page, where each dot of a name
//! is an underscore. They say what this process wrote.

const MIGRATED: &str = "emaigrator.messages.migrated";
const PARKED: &str = "emaigrator.dlq.parked";
const THROTTLED: &str = "emaigrator.ratelimit.429";
const POSSIBLE_DUPLICATE: &str = "emaigrator.messages.possible_duplicate";

/// Puts every counter on the page with 0: an `increase()` over a counter that appears with 1 would
/// miss that one.
pub(crate) fn register() {
    for name in [MIGRATED, PARKED, THROTTLED, POSSIBLE_DUPLICATE] {
        ::metrics::counter!(name).increment(0);
    }
}

/// A row is now `Migrated`. Not counted: a row that is found already at the destination (`adopt`).
pub(crate) fn migrated() {
    ::metrics::counter!(MIGRATED).increment(1);
}

/// A row is now `Failed`. Not counted: a message that is unreadable when it is listed.
pub(crate) fn parked() {
    ::metrics::counter!(PARKED).increment(1);
}

/// A server asked for a wait.
pub(crate) fn throttled() {
    ::metrics::counter!(THROTTLED).increment(1);
}

/// A message without a Message-ID is written again, and no draft of it is known (R-25).
pub(crate) fn possible_duplicate() {
    ::metrics::counter!(POSSIBLE_DUPLICATE).increment(1);
}
