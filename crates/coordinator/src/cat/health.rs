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

/// The one-row `_cat/health` answer for `cluster` in stock's columns
/// (`RestHealthAction`): `epoch` and `timestamp` from `now_secs` when given
/// (`ts` not false), then the status, the node count as total and as data
/// nodes, no cluster manager, and the shard counts. Without an index asked
/// about, `shards` and `pri` are `-`; the counts nothing here has (relocating,
/// initializing, pending tasks) are 0, as they always are.
#[must_use]
pub fn answer(
    cluster: &str,
    health: &Health,
    now_secs: Option<u64>,
    format: Option<&str>,
    verbose: bool,
) -> Answer {
    let cells = cells(cluster, health);
    match now_secs {
        None => {
            let mut table = Table::new(COLUMNS);
            table.row(cells);
            table.answer(format, verbose, None)
        }
        Some(now) => {
            let mut headers = ["epoch", "timestamp"].iter().chain(&COLUMNS).copied();
            let mut table = Table::new(std::array::from_fn(|_| headers.next().unwrap_or("")));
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
            table.answer(format, verbose, None)
        }
    }
}

/// `HH:MM:SS` in UTC for `secs` since the epoch.
fn clock(secs: u64) -> String {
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
        .saturating_add(health.unservable_shards);
    let (shards, unassign) = if scoped {
        // ALLOC: two short cells.
        (
            health.active_shards.to_string(),
            health.unservable_shards.to_string(),
        )
    } else {
        // ALLOC: two short cells.
        ("-".to_owned(), "0".to_owned())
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
