//! The index tables of `_list/indices` and `_cat/indices`: the row, what a
//! request asks for, and the token that resumes a prefix walk.
//!
//! `_list` answers a page at a time; `_cat` answers the whole of what its
//! pattern resolves to under the pattern cap and is never paged. The row has
//! no document count: it is a shard fact no record holds. The size and the
//! live document count of a commit are drawn only when `h` names them, as
//! reading them costs a GET a shard
//! ([cat-store-size](../../../../docs/specs/cat-store-size/SPEC.md),
//! [cat-docs-count](../../../../docs/specs/cat-docs-count/SPEC.md)).

use super::table::Table;
use super::token;
use crate::route::resolve::{Refusal, is_prefix_pattern};

/// Rows in a page when `size` is not given.
pub const DEFAULT_SIZE: usize = 500;

/// The most rows a page may ask for.
pub const MAX_SIZE: usize = 5000;

/// The version a token starts with.
const TOKEN_VERSION: &str = "1\n";

/// What a `_list/indices` request asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paging {
    /// The prefix walked; nothing for named indices, answered in one page.
    pub prefix: Option<String>,
    /// The name to resume after; nothing for the first page.
    pub after: Option<String>,
    /// Rows in a page.
    pub size: usize,
}

/// Stock's other names for the index table's columns (`RestIndicesAction`).
const ALIASES: &[(&str, &str)] = &[
    ("h", "health"),
    ("s", "status"),
    ("i", "index"),
    ("idx", "index"),
    ("id", "uuid"),
    ("p", "pri"),
    ("shards.primary", "pri"),
    ("shardsPrimary", "pri"),
    ("r", "rep"),
    ("shards.replica", "rep"),
    ("shardsReplica", "rep"),
    ("ss", "store.size"),
    ("storeSize", "store.size"),
    ("dc", "docs.count"),
    ("docsCount", "docs.count"),
    ("dd", "docs.deleted"),
    ("docsDeleted", "docs.deleted"),
];

/// The columns drawn when `h` names none: every one that reads no shard.
const DEFAULTS: &[&str] = &[
    "health",
    "status",
    "index",
    "uuid",
    "pri",
    "rep",
    "mapping_version",
];

/// The size columns, filled by a read of each shard's live commit.
pub const SIZE_COLUMNS: [&str; 2] = ["store.size", "pri.store.size"];

/// The document columns, filled by the same read of each shard's live commit.
pub const DOC_COLUMNS: [&str; 4] = [
    "docs.count",
    "docs.deleted",
    "pri.docs.count",
    "pri.docs.deleted",
];

/// The empty index table, stock's leading columns first.
#[must_use]
pub fn table() -> Table<13> {
    Table::new([
        "health",
        "status",
        "index",
        "uuid",
        "pri",
        "rep",
        "mapping_version",
        "store.size",
        "pri.store.size",
        "docs.count",
        "docs.deleted",
        "pri.docs.count",
        "pri.docs.deleted",
    ])
    .with_aliases(ALIASES)
    .with_defaults(DEFAULTS)
}

/// Where the store size is in a row.
pub const SIZE_AT: usize = 7;

/// Whether `sort` (the `s` parameter) orders by a size column.
#[must_use]
pub fn sorts_by_size(sort: Option<&str>) -> bool {
    sorts_by(sort, &SIZE_COLUMNS)
}

/// Whether `sort` (the `s` parameter) orders by a document column.
#[must_use]
pub fn sorts_by_docs(sort: Option<&str>) -> bool {
    sorts_by(sort, &DOC_COLUMNS)
}

fn sorts_by(sort: Option<&str>, columns: &[&str]) -> bool {
    sort.is_some_and(|sort| {
        sort.split(',').map(str::trim).any(|key| {
            let name = key
                .strip_suffix(":desc")
                .or_else(|| key.strip_suffix(":asc"))
                .unwrap_or(key);
            columns.contains(&name)
                || ALIASES
                    .iter()
                    .any(|(alias, header)| *alias == name && columns.contains(header))
        })
    })
}

/// Whether `table` draws a size column, so its shards' commits must be read.
#[must_use]
pub fn draws_size(table: &Table<13>) -> bool {
    SIZE_COLUMNS.iter().any(|c| table.draws(c))
}

/// Whether `table` draws a document column, so its shards' commits must be read.
#[must_use]
pub fn draws_docs(table: &Table<13>) -> bool {
    DOC_COLUMNS.iter().any(|c| table.draws(c))
}

/// The unit `bytes` names (`ByteSizeUnit`), as its divisor; none draws a
/// size as stock's `ByteSizeValue` does, in the largest unit it reaches.
///
/// # Errors
///
/// The words of the refusal of a unit stock does not know.
pub fn byte_unit(bytes: Option<&str>) -> Result<Option<u64>, String> {
    let Some(unit) = bytes else {
        return Ok(None);
    };
    let power = match unit {
        "b" => 0,
        "k" | "kb" => 1,
        "m" | "mb" => 2,
        "g" | "gb" => 3,
        "t" | "tb" => 4,
        "p" | "pb" => 5,
        // ALLOC: error path; one message.
        other => {
            return Err(format!(
                "failed to parse setting [bytes] with value [{other}]"
            ));
        }
    };
    Ok(Some(1024u64.pow(power)))
}

/// A size cell: whole `unit`s when one is named, else stock's
/// `ByteSizeValue.toString` (`Strings.format1Decimals`: one decimal, cut
/// not rounded, and none when it is 0), as `208b`, `5.2kb`, `1gb`.
#[must_use]
pub fn size_cell(bytes: u64, unit: Option<u64>) -> String {
    if let Some(unit) = unit {
        // ALLOC: one cell a row.
        return bytes.checked_div(unit).unwrap_or(bytes).to_string();
    }
    let (divisor, suffix) = [
        (1u64 << 50, "pb"),
        (1 << 40, "tb"),
        (1 << 30, "gb"),
        (1 << 20, "mb"),
        (1 << 10, "kb"),
    ]
    .into_iter()
    .find(|(d, _)| bytes >= *d)
    .unwrap_or((1, "b"));
    let whole = bytes.checked_div(divisor).unwrap_or(bytes);
    // One decimal, cut: tenths of the unit past the whole ones.
    let tenth = bytes
        .checked_rem(divisor)
        .unwrap_or(0)
        .saturating_mul(10)
        .checked_div(divisor)
        .unwrap_or(0);
    if tenth == 0 {
        // ALLOC: one cell a row.
        format!("{whole}{suffix}")
    } else {
        // ALLOC: one cell a row.
        format!("{whole}.{tenth}{suffix}")
    }
}

/// Adds an open index with size cells left null until filled.
pub fn row(table: &mut Table<13>, name: &str, uuid: &str, shards: u32, mapping_version: u64) {
    row_with_state(table, name, uuid, shards, mapping_version, false);
}

/// Adds an index with the access state from its descriptor.
pub fn row_with_state(
    table: &mut Table<13>,
    name: &str,
    uuid: &str,
    shards: u32,
    mapping_version: u64,
    closed: bool,
) {
    // ALLOC: the thirteen cells of one row, bounded by the name and uuid.
    table.row([
        // ALLOC: constant cells.
        "green".to_owned(),
        if closed { "close" } else { "open" }.to_owned(),
        // ALLOC: the name and uuid cells.
        name.to_owned(),
        uuid.to_owned(),
        // ALLOC: the numeric cells of one row.
        shards.to_string(),
        // ALLOC: constant cell.
        "0".to_owned(),
        // ALLOC: the version cell.
        mapping_version.to_string(),
        // ALLOC: constant cells, until a read fills them.
        super::table::NULL.to_owned(),
        super::table::NULL.to_owned(),
        // ALLOC: constant cells, until a read fills them.
        super::table::NULL.to_owned(),
        super::table::NULL.to_owned(),
        // ALLOC: constant cells, until a read fills them.
        super::table::NULL.to_owned(),
        super::table::NULL.to_owned(),
    ]);
}

/// The token that resumes a walk over `prefix` after `after`.
#[must_use]
pub fn token(prefix: &str, after: &str) -> String {
    // ALLOC: one token, bounded by a name.
    token::encode(format!("{TOKEN_VERSION}{prefix}\n{after}").as_bytes())
}

fn illegal(reason: impl Into<String>) -> Refusal {
    Refusal::new(400, "illegal_argument_exception", reason)
}

fn tainted() -> Refusal {
    illegal(
        "Parameter [next_token] has been tainted and is incorrect. Please provide a valid \
         [next_token].",
    )
}

/// Decides a request over `index`: the refusal, or the walk it asks for
/// (nothing for a `_cat` request, which is not paged).
///
/// # Errors
///
/// A [`Refusal`] in the shell's words: an unsupported cat column option, a
/// `_cat` request that pages, a `size` that is not a number or outside 1 to
/// [`MAX_SIZE`], a `next_token` on anything but one prefix pattern, or a
/// token that does not decode or belongs to another prefix.
pub fn plan(
    listing: bool,
    index: &str,
    size: Option<&str>,
    next_token: Option<&str>,
    cat_unsupported: Option<&str>,
) -> Result<Option<Paging>, Refusal> {
    if let Some(reason) = cat_unsupported {
        return Err(Refusal::new(501, "unsupported_cat_parameter", reason));
    }
    if !listing {
        if size.is_some() || next_token.is_some() {
            return Err(illegal(
                "_cat/indices is not paginated; _list/indices takes size and next_token",
            ));
        }
        return Ok(None);
    }
    let size = page_size(size)?;
    // Java's `String.trim`: characters up to a space, not all Unicode space.
    let expression = index.trim_matches(|c: char| c <= ' ');
    if expression.contains(',') || !is_prefix_pattern(expression) {
        if next_token.is_some() {
            // ALLOC: one message, bounded by the expression.
            return Err(illegal(format!(
                "next_token resumes a walk over one prefix pattern, and [{index}] is not one"
            )));
        }
        return Ok(Some(Paging {
            prefix: None,
            after: None,
            size,
        }));
    }
    let prefix = expression.strip_suffix('*').unwrap_or(expression);
    let after = match next_token {
        None => None,
        Some(text) => {
            let bytes = token::decode(text).ok_or_else(tainted)?;
            let decoded = String::from_utf8_lossy(&bytes);
            let rest = decoded.strip_prefix(TOKEN_VERSION).ok_or_else(tainted)?;
            let (token_prefix, after) = rest.split_once('\n').ok_or_else(tainted)?;
            if token_prefix != prefix {
                return Err(tainted());
            }
            // ALLOC: one name.
            Some(after.to_owned())
        }
    };
    Ok(Some(Paging {
        // ALLOC: one prefix.
        prefix: Some(prefix.to_owned()),
        after,
        size,
    }))
}

fn page_size(size: Option<&str>) -> Result<usize, Refusal> {
    let Some(text) = size else {
        return Ok(DEFAULT_SIZE);
    };
    // ALLOC: one message, bounded by the text.
    let n = text
        .parse::<i32>()
        .map_err(|_| illegal(format!("size must be a number, got [{text}]")))?;
    match usize::try_from(n) {
        Ok(n) if (1..=MAX_SIZE).contains(&n) => Ok(n),
        // ALLOC: one message.
        _ => Err(illegal(format!(
            "size must be between 1 and [{MAX_SIZE}], got [{n}]"
        ))),
    }
}
