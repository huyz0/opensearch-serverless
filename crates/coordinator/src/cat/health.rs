//! The `_cat/health` row.

use super::table::{Answer, Table};
use crate::cluster::health::Health;

/// Stock's `_cat/health` columns after the two time columns.
const COLUMNS: [&str; 13] = [
    "cluster",
    "status",
    "node.total",
    "node.data",
    "discovered_cluster_manager",
    "shards",
    "pri",
    "relo",
    "init",
    "unassign",
    "pending_tasks",
    "max_task_wait_time",
    "active_shards_percent",
];

/// Stock's other names for the columns (`RestHealthAction`, `Table`); `t`
/// is the epoch while there is one, else the shard count.
const ALIASES: &[(&str, &str)] = &[
    ("t", "epoch"),
    ("time", "epoch"),
    ("ts", "timestamp"),
    ("hms", "timestamp"),
    ("hhmmss", "timestamp"),
    ("cl", "cluster"),
    ("st", "status"),
    ("nt", "node.total"),
    ("nodeTotal", "node.total"),
    ("nd", "node.data"),
    ("nodeData", "node.data"),
    ("dcm", "discovered_cluster_manager"),
    ("dm", "discovered_cluster_manager"),
    ("discovered_master", "discovered_cluster_manager"),
    ("t", "shards"),
    ("sh", "shards"),
    ("shards.total", "shards"),
    ("shardsTotal", "shards"),
    ("p", "pri"),
    ("shards.primary", "pri"),
    ("shardsPrimary", "pri"),
    ("r", "relo"),
    ("shards.relocating", "relo"),
    ("shardsRelocating", "relo"),
    ("i", "init"),
    ("shards.initializing", "init"),
    ("shardsInitializing", "init"),
    ("u", "unassign"),
    ("shards.unassigned", "unassign"),
    ("shardsUnassigned", "unassign"),
    ("pt", "pending_tasks"),
    ("pendingTasks", "pending_tasks"),
    ("mtwt", "max_task_wait_time"),
    ("maxTaskWaitTime", "max_task_wait_time"),
    ("asp", "active_shards_percent"),
    ("activeShardsPercent", "active_shards_percent"),
];

/// The one-row `_cat/health` answer for `cluster` in stock's columns
/// (`RestHealthAction`): `epoch` and `timestamp` from `now_secs` when given
/// (`ts` not false), then the status, the node count as total and as data
/// nodes, no cluster manager, and the shard counts. Without an index asked
/// about, `shards` and `pri` are `-`; the counts nothing here has (relocating,
/// initializing, pending tasks) are 0, as they always are. `shape` is the
/// request's `h` and `s`.
///
/// # Errors
///
/// The words of the refusal of an unknown sort key.
pub fn answer(
    cluster: &str,
    health: &Health,
    now_secs: Option<u64>,
    (format, verbose): (Option<&str>, bool),
    (columns, sort): (Option<&str>, Option<&str>),
) -> Result<Answer, String> {
    let cells = cells(cluster, health);
    match now_secs {
        None => {
            let mut table = Table::new(COLUMNS).with_aliases(ALIASES);
            table.row(cells);
            table.shape(columns, sort)?;
            Ok(table.answer(format, verbose, None))
        }
        Some(now) => {
            let mut headers = ["epoch", "timestamp"].iter().chain(&COLUMNS).copied();
            let mut table = Table::new(std::array::from_fn(|_| headers.next().unwrap_or("")))
                .with_aliases(ALIASES);
            let [a, b, c, d, e, f, g, h, i, j, k, l, m] = cells;
            // ALLOC: the two time cells.
            table.row([
                now.to_string(),
                clock(now),
                a,
                b,
                c,
                d,
                e,
                f,
                g,
                h,
                i,
                j,
                k,
                l,
                m,
            ]);
            table.shape(columns, sort)?;
            Ok(table.answer(format, verbose, None))
        }
    }
}

/// `HH:MM:SS` in UTC for `secs` since the epoch.
pub(super) fn clock(secs: u64) -> String {
    let day = secs % 86_400;
    // ALLOC: one short cell.
    format!("{:02}:{:02}:{:02}", day / 3600, day % 3600 / 60, day % 60)
}

fn cells(cluster: &str, health: &Health) -> [String; 13] {
    // ALLOC: the cells of one row: short strings.
    let nodes = health.nodes.to_string();
    let scoped = !health.indices.is_empty();
    let total = health
        .active_shards
        .saturating_add(health.unservable_shards)
        .saturating_add(health.short_shards);
    let unassigned = health.unservable_shards.saturating_add(health.short_shards);
    let (shards, unassign) = if scoped {
        // ALLOC: two short cells.
        (
            health.active_shards.to_string(),
            // ALLOC: one short cell.
            unassigned.to_string(),
        )
    } else {
        // ALLOC: two short cells.
        ("-".to_owned(), health.short_shards.to_string())
    };
    let percent = if scoped && total > 0 {
        100.0 * health.active_shards as f64 / total as f64
    } else {
        100.0
    };
    // ALLOC: the cells of the one row.
    [
        cell(cluster),
        cell(health.status.as_str()),
        nodes.clone(),
        nodes,
        cell("false"),
        shards.clone(),
        shards,
        cell("0"),
        cell("0"),
        unassign,
        cell("0"),
        cell("-"),
        // ALLOC: one short cell.
        format!("{percent:.1}%"),
    ]
}

/// One cell.
fn cell(text: &str) -> String {
    // ALLOC: one short cell.
    text.to_owned()
}
