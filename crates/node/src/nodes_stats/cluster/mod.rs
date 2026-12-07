//! Cluster statistics projected from held leases and local host metrics.

use std::io::{self, Write};

use oss_format::NodeLease;
use oss_rest::{JSON, Request, Response, RestError, write_json_str};

use super::{NodesService, STOCK_VERSION, epoch_millis, percent};
use crate::proc_stats::{SAMPLE_SCRATCH_BYTES, Sample};

mod node_selectors;
mod selection;
use node_selectors::{NodeSelectors, worker_has_role};
use selection::Selection;

const ROLES: [&str; 7] = [
    "cluster_manager",
    "data",
    "ingest",
    "remote_cluster_client",
    "search",
    "warm",
    "ml",
];

const INDEX_SECTIONS: &[(&str, &str)] = &[
    ("docs", r#"{"count":0,"deleted":0}"#),
    ("store", r#"{"size_in_bytes":0,"reserved_in_bytes":0}"#),
    ("fielddata", r#"{"memory_size_in_bytes":0,"evictions":0}"#),
    (
        "query_cache",
        r#"{"memory_size_in_bytes":0,"total_count":0,"hit_count":0,"miss_count":0,"cache_size":0,"cache_count":0,"evictions":0}"#,
    ),
    ("completion", r#"{"size_in_bytes":0}"#),
    ("segments", r#"{"count":0,"memory_in_bytes":0}"#),
];

#[derive(Default)]
struct Members {
    total: usize,
    shards: u64,
    local: bool,
    roles: [usize; ROLES.len()],
    coordinating_only: usize,
}

impl Members {
    fn add(&mut self, lease: &NodeLease, local: &str) {
        self.total = self.total.saturating_add(1);
        self.shards = self
            .shards
            .saturating_add(u64::try_from(lease.held).unwrap_or(0));
        self.local |= lease.node_id == local;
        for (role, count) in ROLES.iter().zip(&mut self.roles) {
            if worker_has_role(lease, role) {
                *count = count.saturating_add(1);
            }
        }
        self.coordinating_only = self
            .coordinating_only
            .saturating_add(usize::from(worker_has_role(lease, "coordinating_only")));
    }
}

impl NodesService {
    pub(super) fn cluster_stats(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let selector_bytes = req.raw_path().len().saturating_add(req.raw_query().len());
        let reply_capacity = self
            .cluster
            .len()
            .saturating_mul(6)
            .saturating_add(12 << 10);
        req.body().reserve(
            selector_bytes
                .saturating_mul(96)
                .saturating_add(reply_capacity),
        )?;
        if let Some(timeout) = req.param("timeout") {
            oss_coordinator::indices::time_value::parse(&timeout, "ClusterStatsRequest.timeout")
                .map_err(RestError::illegal_argument)?;
        }
        let metric = req.path_param("metric").or_else(|| req.param("metric"));
        let index_metric = req
            .path_param("index_metric")
            .or_else(|| req.param("index_metric"));
        let path = oss_rest::decode_component(req.raw_path(), false)
            .unwrap_or_else(|_| std::borrow::Cow::Borrowed(req.raw_path()));
        let selected = Selection::parse(&path, metric.as_deref(), index_metric.as_deref())?;
        let selector = req.path_param("node_id").or_else(|| req.param("nodeId"));
        let mut nodes = NodeSelectors::new(selector.as_deref());
        let mut members = Members::default();
        let mut invalid = None;
        let available = self.source.visit_members(&mut |view| {
            let leases = view.iter();
            if let Err(value) = nodes.prepare(leases.clone()) {
                invalid = Some(value);
                return;
            }
            for lease in leases.filter(|lease| nodes.contains(lease, &self.local)) {
                members.add(lease, &self.local);
            }
        });
        if !available {
            return Err(super::super::membership_unavailable());
        }
        if let Some(value) = invalid {
            // ALLOC: one bounded diagnostic, after releasing the member snapshot.
            return Err(RestError::illegal_argument(format!(
                "Failed to parse value [{value}] as only [true] or [false] are allowed."
            )));
        }

        let now = epoch_millis();
        let n = members.total;
        // ALLOC: the fixed cluster response, reserved above.
        let mut out = Vec::with_capacity(reply_capacity);
        write!(
            out,
            "{{\"_nodes\":{{\"total\":{n},\"successful\":{n},\"failed\":0}},\"cluster_name\":"
        )?;
        write_json_str(&mut out, &self.cluster)?;
        write!(out, ",\"cluster_uuid\":\"_na_\",\"timestamp\":{now}")?;
        if n != 0 && (nodes.is_default() || members.roles[0] != 0) {
            out.write_all(b",\"status\":\"green\"")?;
        }
        if selected.has("indices") {
            write_indices(&mut out, &selected, members.shards)?;
        }
        if selected.has_nodes() {
            let sample = if members.local && (selected.has("os") || selected.has("process")) {
                req.body().reserve(SAMPLE_SCRATCH_BYTES)?;
                Some(self.sampler.sample())
            } else {
                None
            };
            write_nodes(&mut out, &selected, &members, sample.as_ref())?;
        }
        out.push(b'}');
        resp.send(200, JSON, &out)
    }
}

fn write_indices(out: &mut impl Write, wants: &Selection<'_>, shards: u64) -> io::Result<()> {
    out.write_all(b",\"indices\":{\"count\":0")?;
    if wants.has_index("shards") {
        write!(
            out,
            ",\"shards\":{{\"total\":{shards},\"primaries\":{shards},\"replication\":0.0}}"
        )?;
    }
    for (name, value) in INDEX_SECTIONS {
        if wants.has_index(name) {
            write!(out, ",\"{name}\":{value}")?;
        }
    }
    out.write_all(b"}")
}

fn write_nodes(
    out: &mut impl Write,
    wants: &Selection<'_>,
    members: &Members,
    sample: Option<&Sample>,
) -> io::Result<()> {
    write!(
        out,
        ",\"nodes\":{{\"count\":{{\"total\":{},\"coordinating_only\":{}",
        members.total, members.coordinating_only
    )?;
    for (role, count) in ROLES.into_iter().zip(members.roles) {
        write!(out, ",\"{role}\":{count}")?;
    }
    write!(out, ",\"master\":{}}},\"versions\":[", members.roles[0])?;
    if members.total != 0 {
        write!(out, "\"{STOCK_VERSION}\"")?;
    }
    out.write_all(b"]")?;
    if wants.has("os") {
        write_os(out, sample)?;
    }
    if wants.has("process") {
        let cpu = sample.map_or(0, |s| s.cpu_percent);
        let fds = sample.map_or(0, |s| s.open_fds);
        write!(
            out,
            ",\"process\":{{\"cpu\":{{\"percent\":{cpu}}},\"open_file_descriptors\":{{\"min\":{fds},\"max\":{fds},\"avg\":{fds}}}}}"
        )?;
    }
    for (metric, json) in [
        (
            "jvm",
            r#"{"max_uptime_in_millis":0,"versions":[],"mem":{"heap_used_in_bytes":0,"heap_max_in_bytes":0},"threads":0}"#,
        ),
        (
            "fs",
            r#"{"total_in_bytes":0,"free_in_bytes":0,"available_in_bytes":0}"#,
        ),
        ("plugins", "[]"),
    ] {
        if wants.has(metric) {
            write!(out, ",\"{metric}\":{json}")?;
        }
    }
    out.write_all(b"}")
}

fn write_os(out: &mut impl Write, sample: Option<&Sample>) -> io::Result<()> {
    let cpus = sample.map_or(0, |_| {
        std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
    });
    let total = sample.map_or(0, |s| s.mem_total);
    let free = sample.map_or(0, |s| s.mem_available);
    let used = total.saturating_sub(free);
    write!(
        out,
        ",\"os\":{{\"available_processors\":{cpus},\"allocated_processors\":{cpus},\"mem\":{{\"total_in_bytes\":{total},\"free_in_bytes\":{free},\"used_in_bytes\":{used},\"free_percent\":{},\"used_percent\":{}}}}}",
        percent(free, total),
        percent(used, total)
    )
}
