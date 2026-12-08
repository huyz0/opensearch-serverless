//! The shard table of `_cat/shards`: a row a live shard, read from the
//! index records alone unless `store` is drawn.
//!
//! There is no replica, so every row is a primary; and no shard is
//! unassigned, since one nobody writes is still served from its blobs (the
//! health route counts it active), so every row is `STARTED`. There is no
//! document count: no record holds one. The size of a shard's live commit is
//! drawn only when `h` names it, as reading it costs a GET a shard
//! ([cat-shards](../../../../docs/specs/cat-shards/SPEC.md)).

use super::table::Table;

#[path = "shards/paging.rs"]
mod paging;

pub use paging::{ShardCursor, ShardPage, ShardPageError, shard_token};

/// Stock's other names for the shard table's columns (`RestShardsAction`).
const ALIASES: &[(&str, &str)] = &[
    ("i", "index"),
    ("idx", "index"),
    ("s", "shard"),
    ("sh", "shard"),
    ("p", "prirep"),
    ("pr", "prirep"),
    ("primaryOrReplica", "prirep"),
    ("st", "state"),
    ("sto", "store"),
];

/// The columns drawn when `h` names none: every one that reads no shard.
const DEFAULTS: &[&str] = &["index", "shard", "prirep", "state"];

/// The size column, filled by a read of the shard's live commit.
pub const SIZE_COLUMN: &str = "store";

/// The size column's position in a row.
pub const SIZE_AT: usize = 4;

/// The empty shard table, in stock's column order.
#[must_use]
pub fn table() -> Table<5> {
    Table::new(["index", "shard", "prirep", "state", SIZE_COLUMN])
        .with_aliases(ALIASES)
        .with_defaults(DEFAULTS)
}

/// Whether `sort` (the `s` parameter) orders by the size column.
#[must_use]
pub fn sorts_by_size(sort: Option<&str>) -> bool {
    sort.is_some_and(|sort| {
        sort.split(',').map(str::trim).any(|key| {
            let name = key
                .strip_suffix(":desc")
                .or_else(|| key.strip_suffix(":asc"))
                .unwrap_or(key);
            name == SIZE_COLUMN || name == "sto"
        })
    })
}

/// Adds a shard's row: a started primary, its size `null` until filled.
pub fn row(table: &mut Table<5>, index: &str, shard: u32) {
    // ALLOC: the five cells of one row, bounded by the index name.
    table.row([
        index.to_owned(),
        // ALLOC: the shard number's cell.
        shard.to_string(),
        // ALLOC: constant cells, the size until a read fills it.
        "p".to_owned(),
        "STARTED".to_owned(),
        "null".to_owned(),
    ]);
}
