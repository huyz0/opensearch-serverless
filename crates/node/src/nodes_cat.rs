//! The table of `GET /_cat/nodes`: stock's columns, each node's row filled from its
//! lease, and the asking node's own from `/proc`
//! ([stock-discovery](../../../docs/specs/stock-discovery/SPEC.md)).

use oss_coordinator::cat::indices;
use oss_coordinator::cat::table::Table;
use oss_format::NodeLease;
use oss_rest::{Request, Response, RestError};

use super::roles::{abbreviations, shown_roles};
use super::{NodesService, host_of, publish_address};
use crate::info_route::STOCK_VERSION;
use crate::proc_stats::Sample;
use crate::route_util::{flag, send_table};

/// The columns, in stock's order (`RestNodesAction#getTableWithHeader`), less the
/// per-index counters a node of this engine does not keep.
const COLUMNS: [&str; 26] = [
    "id",
    "pid",
    "ip",
    "port",
    "http_address",
    "version",
    "type",
    "build",
    "jdk",
    "heap.percent",
    "heap.max",
    "ram.current",
    "ram.percent",
    "ram.max",
    "file_desc.current",
    "file_desc.percent",
    "file_desc.max",
    "cpu",
    "load_1m",
    "load_5m",
    "load_15m",
    "uptime",
    "node.role",
    "node.roles",
    "cluster_manager",
    "name",
];

/// The columns drawn when `h` names none.
const DEFAULTS: &[&str] = &[
    "ip",
    "heap.percent",
    "ram.percent",
    "cpu",
    "load_1m",
    "load_5m",
    "load_15m",
    "node.role",
    "node.roles",
    "cluster_manager",
    "name",
];

/// Stock's other names for the columns.
const ALIASES: &[(&str, &str)] = &[
    ("i", "ip"),
    ("nodeId", "id"),
    ("p", "pid"),
    ("po", "port"),
    ("http", "http_address"),
    ("v", "version"),
    ("t", "type"),
    ("b", "build"),
    ("j", "jdk"),
    ("hp", "heap.percent"),
    ("heapPercent", "heap.percent"),
    ("rc", "ram.current"),
    ("ramCurrent", "ram.current"),
    ("rp", "ram.percent"),
    ("ramPercent", "ram.percent"),
    ("rm", "ram.max"),
    ("ramMax", "ram.max"),
    ("fdc", "file_desc.current"),
    ("fileDescriptorCurrent", "file_desc.current"),
    ("fdp", "file_desc.percent"),
    ("fileDescriptorPercent", "file_desc.percent"),
    ("fdm", "file_desc.max"),
    ("fileDescriptorMax", "file_desc.max"),
    ("l", "load_1m"),
    ("u", "uptime"),
    ("r", "node.role"),
    ("role", "node.role"),
    ("nodeRole", "node.role"),
    ("rs", "node.roles"),
    ("cm", "cluster_manager"),
    ("m", "cluster_manager"),
    ("master", "cluster_manager"),
    ("n", "name"),
    ("hm", "heap.max"),
];

/// Stock's `TimeValue` text: the largest unit the span reaches, one decimal, no `.0`.
pub(super) fn time_cell(millis: u64) -> String {
    let (unit, suffix) = [
        (86_400_000_u64, "d"),
        (3_600_000, "h"),
        (60_000, "m"),
        (1_000, "s"),
    ]
    .into_iter()
    .find(|(unit, _)| millis >= *unit)
    .unwrap_or((1, "ms"));
    if unit == 1 {
        // ALLOC: one cell.
        return format!("{millis}ms");
    }
    let tenths = millis.saturating_mul(10).checked_div(unit).unwrap_or(0);
    let (whole, tenth) = (
        tenths.checked_div(10).unwrap_or(0),
        tenths.checked_rem(10).unwrap_or(0),
    );
    // ALLOC: one cell.
    if tenth == 0 {
        format!("{whole}{suffix}")
    } else {
        format!("{whole}.{tenth}{suffix}")
    }
}

/// The share of `whole` that `part` is, 0 to 100, 0 for no whole.
fn percent(part: u64, whole: u64) -> u64 {
    part.saturating_mul(100).checked_div(whole).unwrap_or(0)
}

impl NodesService {
    /// `_cat/nodes`. The asking node's row carries its pid, HTTP address, uptime and
    /// `/proc` figures; another node's leaves those cells `null`, as a lease holds
    /// none and a node never asks a peer.
    pub(super) fn cat(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let full = flag(req, "full_id", false);
        let unit = indices::byte_unit(req.param("bytes").as_deref())
            .map_err(RestError::illegal_argument)?;
        let sample = self.sampler.sample();
        let mut table = Table::new(COLUMNS)
            .with_defaults(DEFAULTS)
            .with_aliases(ALIASES);
        for lease in self.members()?.iter() {
            let own = lease.node_id == self.local;
            table.row_opt(self.cat_row(lease, own.then_some(&sample), full, unit));
        }
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
    }

    fn cat_row(
        &self,
        lease: &NodeLease,
        own: Option<&Sample>,
        full: bool,
        unit: Option<u64>,
    ) -> [Option<String>; 26] {
        let host = host_of(&lease.address);
        let port = lease.address.rsplit_once(':').map(|(_, p)| p.to_owned());
        let id = if full {
            lease.node_id.clone()
        } else {
            lease.node_id.chars().take(4).collect()
        };
        let cell = |f: fn(&Sample) -> String| own.map(f);
        let used = own.map(|s| s.mem_total.saturating_sub(s.mem_available));
        [
            Some(id),
            own.map(|_| std::process::id().to_string()),
            Some(host.to_owned()),
            port,
            own.and(self.http).map(|bound| publish_address(bound, host)),
            Some(STOCK_VERSION.to_owned()),
            None,
            None,
            None,
            None,
            None,
            used.map(|u| indices::size_cell(u, unit)),
            own.map(|s| {
                percent(s.mem_total.saturating_sub(s.mem_available), s.mem_total).to_string()
            }),
            own.map(|s| indices::size_cell(s.mem_total, unit)),
            cell(|s| s.open_fds.to_string()),
            cell(|s| percent(s.open_fds, s.max_fds).to_string()),
            cell(|s| s.max_fds.to_string()),
            cell(|s| s.os_cpu_percent.to_string()),
            cell(|s| format!("{:.2}", s.load[0])),
            cell(|s| format!("{:.2}", s.load[1])),
            cell(|s| format!("{:.2}", s.load[2])),
            own.map(|_| {
                time_cell(u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX))
            }),
            Some(abbreviations(&shown_roles(lease))),
            Some(shown_roles(lease).join(",")),
            Some("-".to_owned()),
            Some(lease.display_name().to_owned()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::{percent, time_cell};

    #[test]
    fn a_span_prints_in_its_largest_unit_with_one_decimal() {
        assert_eq!(time_cell(0), "0ms");
        assert_eq!(time_cell(999), "999ms");
        assert_eq!(time_cell(1_000), "1s");
        assert_eq!(time_cell(18_900), "18.9s");
        assert_eq!(time_cell(60_000), "1m");
        assert_eq!(time_cell(90_000), "1.5m");
        assert_eq!(time_cell(3_600_000), "1h");
        assert_eq!(time_cell(5_400_000), "1.5h");
        assert_eq!(time_cell(86_400_000), "1d");
        assert_eq!(time_cell(129_600_000), "1.5d");
        assert!(time_cell(u64::MAX).ends_with('d'));
    }

    #[test]
    fn a_percent_is_the_share_and_zero_without_a_whole() {
        assert_eq!(percent(1, 4), 25);
        assert_eq!(percent(5, 0), 0);
        assert_eq!(percent(u64::MAX, 1), u64::MAX);
    }
}
