//! The `serverless_cost` node stats section
//! ([spec](../../../docs/specs/ebs-cost-meter/SPEC.md)): what this node
//! spent of the costs EBS mode bills apart from S3 requests: state
//! operations, transport bytes by zone path, and disk operations of the
//! quorum log replica and the local copies; and what the lease
//! heartbeat's judgements did, with the store reads they made; and what
//! this node's reads of the members registers were for.
//!
//! Each seam counts in its own crate; this module holds the node's
//! counters and draws them together. The section is always shown, zeros
//! where nothing ran. Counts are totals since the node started: a rate is
//! two samples apart.

use std::sync::{Arc, OnceLock};

use oss_blob::state::{BlobState, MeteredState, StateCounts};
use oss_blob::{BlobStore, Shared, StateStore};

use crate::cost_tap::CostTap;
use crate::heartbeat_counts::HeartbeatCounts;
use crate::search::SearchService;

/// The backend label of the node's state operations: the object store's
/// registers.
pub const STATE_BACKEND: &str = "object_store";

/// The backend label of the registers kept on the state group.
pub const GROUP_BACKEND: &str = "state_group";

/// The node's cost counters, one of each.
pub struct CostParts {
    tap: Arc<CostTap>,
    state: Arc<StateCounts>,
    group: Arc<StateCounts>,
    replica: Arc<oss_quorum_log::DiskCounts>,
    groups: OnceLock<Arc<crate::state_role::Health>>,
    heartbeat: Arc<HeartbeatCounts>,
    lease_reads: OnceLock<Arc<oss_cluster::LeaseReadCounts>>,
}

impl CostParts {
    /// Counters around the transport client's `tap`.
    #[must_use]
    pub fn new(tap: Arc<CostTap>) -> Self {
        Self {
            tap,
            state: Arc::new(StateCounts::new(STATE_BACKEND)),
            group: Arc::new(StateCounts::new(GROUP_BACKEND)),
            replica: Arc::default(),
            groups: OnceLock::new(),
            heartbeat: Arc::default(),
            lease_reads: OnceLock::new(),
        }
    }

    /// Reports the state groups' health in the section from now on.
    pub fn set_state_groups(&self, health: Arc<crate::state_role::Health>) {
        self.groups.set(health).ok();
    }

    /// A state store over `store`'s registers, its calls counted.
    #[must_use]
    pub fn state_over(&self, store: &Arc<dyn BlobStore>) -> Arc<dyn StateStore> {
        // ALLOC: one wrapper a state user, a few a node.
        Arc::new(MeteredState::new(
            Arc::new(BlobState::new(Arc::clone(store))),
            Arc::clone(&self.state),
        ))
    }

    /// `store` (the plugins' registers on another backend) with its calls
    /// counted.
    #[must_use]
    pub fn metered(&self, store: Arc<dyn StateStore>) -> Arc<dyn StateStore> {
        // ALLOC: one wrapper a node, at its start.
        Arc::new(MeteredState::new(store, Arc::clone(&self.group)))
    }

    /// The counts the lease heartbeat's judgements are counted into.
    #[must_use]
    pub fn heartbeat(&self) -> Arc<HeartbeatCounts> {
        Arc::clone(&self.heartbeat)
    }

    /// Shows `membership`'s members register reads in the section from now
    /// on.
    pub fn set_lease_reads(&self, membership: &oss_cluster::Membership) {
        self.lease_reads.set(membership.lease_reads()).ok();
    }

    /// The counts the quorum log replica's disk is counted into.
    #[must_use]
    pub fn replica_disk(&self) -> Arc<oss_quorum_log::DiskCounts> {
        Arc::clone(&self.replica)
    }

    /// The section, with the local copies' disk counts and pin log syncs
    /// when this node keeps copies.
    #[must_use]
    pub fn json(&self, copies: Option<(oss_blob::fs::DiskCount, u64)>) -> String {
        let counts = self.lease_reads.get().cloned().unwrap_or_default();
        draw(
            &[self.state.json(), self.group.json()],
            &self.tap.json(),
            &replica_json(&self.replica.get()),
            &copies_json(copies.unwrap_or_default()),
            self.groups.get().map(|h| h.json()),
            &self.heartbeat.json(),
            (&lease_reads_json(&counts), &peer_view_json(&counts)),
        )
    }
}

/// New cost counters, and the plugin registers of `store` sent through a
/// state store counted into them until the returned guard drops: installed
/// before anything assembled builds a registry.
pub(crate) fn start(
    tap: Arc<CostTap>,
    store: &Arc<dyn BlobStore>,
    group: Option<Arc<dyn StateStore>>,
) -> (Arc<CostParts>, oss_meta::PluginStateGuard) {
    // ALLOC: one set of counters a node, at its start.
    let cost = Arc::new(CostParts::new(tap));
    let plugin = group.map_or_else(|| cost.state_over(store), |g| cost.metered(g));
    let guard = oss_meta::install_plugin_state(store, plugin);
    (cost, guard)
}

/// A state store over `store`'s registers, its calls counted into
/// `assembled`'s cost counters once boot set them.
#[must_use]
pub(crate) fn state_of(
    assembled: &crate::assemble::Assembled,
    store: &Arc<dyn BlobStore>,
) -> Arc<dyn StateStore> {
    match assembled.cost.get() {
        Some(cost) => cost.state_over(store),
        None => {
            debug_assert!(false, "boot sets the cost counters before any state user");
            // ALLOC: one wrapper, only before boot set the counters.
            Arc::new(BlobState::new(Arc::clone(store)))
        }
    }
}

/// The section's drawing for node stats: `cost`'s counters once boot set
/// them, else zeros, with `search`'s local copies when it keeps them.
#[must_use]
pub fn stats_section(
    cost: Arc<OnceLock<Arc<CostParts>>>,
    search: Arc<SearchService<Shared>>,
) -> crate::nodes_route::StatsSection {
    Box::new(move || {
        let copies = search
            .local_copies()
            .map(|c| (c.disk_ops(), c.stats().pin_syncs));
        Some(cost.get().map_or_else(zeros, |parts| parts.json(copies)))
    })
}

/// The section of a node without counters: every family, zeros.
#[must_use]
pub fn zeros() -> String {
    let none = Arc::default();
    draw(
        &[
            StateCounts::new(STATE_BACKEND).json(),
            StateCounts::new(GROUP_BACKEND).json(),
        ],
        &CostTap::new(None).json(),
        &replica_json(&oss_quorum_log::DiskCount::default()),
        &copies_json(Default::default()),
        None,
        &HeartbeatCounts::default().json(),
        (&lease_reads_json(&none), &peer_view_json(&none)),
    )
}

fn draw(
    state: &[String; 2],
    transport: &str,
    replica: &str,
    copies: &str,
    groups: Option<String>,
    heartbeat: &str,
    (lease_reads, peer_view): (&str, &str),
) -> String {
    // A node without the state role has no such member.
    let groups = groups.map_or_else(String::new, |g| format!(",\"state_groups\":{g}"));
    // ALLOC: one stats line a read.
    format!(
        "{{\"state_ops\":{},\"state_group_ops\":{}{groups},\"transport\":{transport},\"disk\":{{\"quorum_log\":{replica},\"local_copies\":{copies}}},\"heartbeat\":{heartbeat},\"lease_reads\":{lease_reads},\"peer_view\":{peer_view}}}",
        state[0], state[1]
    )
}

/// The members register reads by reason, one member a reason.
fn lease_reads_json(counts: &oss_cluster::LeaseReadCounts) -> String {
    let members: Vec<String> = counts
        .named()
        .iter()
        // ALLOC: one member a reason, thirteen, a stats read.
        .map(|(name, count)| format!("\"{name}\":{count}"))
        .collect();
    // ALLOC: as above.
    format!("{{{}}}", members.join(","))
}

/// The peer view counts, one member a count.
fn peer_view_json(counts: &oss_cluster::LeaseReadCounts) -> String {
    let members: Vec<String> = counts
        .views()
        .iter()
        // ALLOC: one member a count, five, a stats read.
        .map(|(name, count)| format!("\"{name}\":{count}"))
        .collect();
    // ALLOC: as above.
    format!("{{{}}}", members.join(","))
}

fn replica_json(c: &oss_quorum_log::DiskCount) -> String {
    // ALLOC: as above.
    format!(
        "{{\"writes\":{},\"write_bytes\":{},\"reads\":{},\"read_bytes\":{},\"syncs\":{},\"dir_syncs\":{},\"iops_optimistic\":{},\"iops_pessimistic\":{}}}",
        c.appends,
        c.append_bytes,
        c.reads,
        c.read_bytes,
        c.syncs,
        c.dir_syncs,
        c.optimistic_ops(),
        c.pessimistic_ops()
    )
}

fn copies_json((c, pin_syncs): (oss_blob::fs::DiskCount, u64)) -> String {
    // ALLOC: as above.
    format!(
        "{{\"writes\":{},\"write_bytes\":{},\"reads\":{},\"read_bytes\":{},\"syncs\":{},\"dir_syncs\":{},\"pin_syncs\":{pin_syncs},\"iops_optimistic\":{},\"iops_pessimistic\":{}}}",
        c.writes,
        c.write_bytes,
        c.reads,
        c.read_bytes,
        c.syncs,
        c.dir_syncs,
        // A pin log append is a write outside the store, then its sync.
        c.optimistic_ops().saturating_add(pin_syncs),
        c.pessimistic_ops()
            .saturating_add(pin_syncs.saturating_mul(2))
    )
}

#[cfg(test)]
#[path = "cost_stats_tests.rs"]
mod tests;
