//! The `_cat/count` row.
//!
//! Ported from `RestCountAction`
//! (server/src/main/java/org/opensearch/rest/action/cat/RestCountAction.java)
//! at OpenSearch 3.10.0: the time the count ran, then the count.

use super::health::clock;
use super::table::{Answer, Table};

/// Stock's `_cat/count` columns.
const COLUMNS: [&str; 3] = ["epoch", "timestamp", "count"];

/// Stock's other names for the columns.
const ALIASES: &[(&str, &str)] = &[
    ("t", "epoch"),
    ("time", "epoch"),
    ("ts", "timestamp"),
    ("hms", "timestamp"),
    ("hhmmss", "timestamp"),
    ("dc", "count"),
    ("docs.count", "count"),
    ("docsCount", "count"),
];

/// Refuses `h` and `s` naming no column, before the count is run.
///
/// # Errors
///
/// The words of the refusal of an unknown sort key.
pub fn check((columns, sort): (Option<&str>, Option<&str>)) -> Result<(), String> {
    Table::new(COLUMNS)
        .with_aliases(ALIASES)
        .shape(columns, sort)
}

/// The one-row `_cat/count` answer: `count` documents, counted at
/// `now_secs`. `shape` is the request's `h` and `s`.
///
/// # Errors
///
/// The words of the refusal of an unknown sort key.
pub fn answer(
    count: u64,
    now_secs: u64,
    (format, verbose): (Option<&str>, bool),
    (columns, sort): (Option<&str>, Option<&str>),
) -> Result<Answer, String> {
    let mut table = Table::new(COLUMNS).with_aliases(ALIASES);
    // ALLOC: the three cells of the one row.
    table.row([now_secs.to_string(), clock(now_secs), count.to_string()]);
    table.shape(columns, sort)?;
    Ok(table.answer(format, verbose, None))
}
