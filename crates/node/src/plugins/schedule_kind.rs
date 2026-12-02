//! A plugin's scheduled jobs as a kind on the shared job loop: it lists the
//! tenants that hold jobs of one kind, and a worker claims the slot of each
//! due job and calls the plugin's `job_run` point
//! (docs/specs/job-framework, slice 5b).
//!
//! A job runs for the slot its period puts `now` in. The first time this node
//! sees a job it only remembers the slot, so a job registered mid-slot runs
//! from the next one; a restarted node skips the slot it restarts in, which
//! another node (or the next slot) covers. At most one node runs a slot: the
//! claim is one compare-and-swap of the job's register.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_ext::manifest::Discovery;
use oss_ext::schedule::{JobRun, encode_run};
use oss_meta::PluginJobStore;

use super::registry::Plugin;
use crate::job_loop::{JobKind, shard_nodes};

/// The fewest milliseconds between two listings of a kind, whatever its floor.
const MIN_EVERY_MS: i64 = 5_000;

/// One job due at a slot.
#[derive(Clone, Debug)]
pub struct Due {
    tenant: String,
    id: String,
    slot: u64,
    interval_ms: u64,
}

/// One plugin's one kind.
pub struct PluginJobKind {
    plugin: Arc<Plugin>,
    kind: String,
    store: Arc<PluginJobStore>,
    every_ms: i64,
    /// This node's id and the kind's namespace, for `shard` placement.
    placement: Option<(String, String)>,
    /// Whether this node lists only the shards it claims.
    by_shard: bool,
    /// The nodes that list each registry shard in `shard` placement.
    claimers: usize,
    last: AtomicI64,
    /// The last slot this node listed for each job it has seen.
    marks: Mutex<HashMap<(String, String), u64>>,
    now: fn() -> u64,
}

impl PluginJobKind {
    /// The kind `kind` of `plugin`, listed at half its shortest period (at
    /// least every five seconds' worth), so no slot is missed.
    #[must_use]
    pub fn new(
        plugin: Arc<Plugin>,
        kind: &str,
        store: Arc<PluginJobStore>,
        (min_interval_s, discovery): (u32, Discovery),
        node: &str,
        now: fn() -> u64,
    ) -> Self {
        // ALLOC: a copy of the node id and the namespace, once a kind.
        let placement = Some((node.to_owned(), format!("p-{}-{kind}", plugin.id())));
        Self {
            plugin,
            // ALLOC: one copy of the kind's name, once a kind.
            kind: kind.to_owned(),
            store,
            every_ms: i64::from(min_interval_s)
                .saturating_mul(500)
                .max(MIN_EVERY_MS),
            placement,
            by_shard: discovery == Discovery::Shard,
            claimers: 2,
            last: AtomicI64::new(0),
            marks: Mutex::new(HashMap::new()),
            now,
        }
    }

    /// Applies the cluster's placement and claimer count over what the kind
    /// declared: `manifest` keeps the declared discovery.
    #[must_use]
    pub fn with_policy(mut self, placement: Option<bool>, claimers: usize) -> Self {
        if let Some(by_shard) = placement {
            self.by_shard = by_shard;
        }
        self.claimers = claimers.clamp(1, 4);
        self
    }

    fn marks(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), u64>> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tenants(&self, live: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        // A kind nobody registered a job in is one read of the marker.
        if !self.store.registry().in_use().unwrap_or(false) {
            return out;
        }
        let Ok(shards) = self.store.registry().visit_shards() else {
            return out;
        };
        for shard in shards {
            // In `shard` placement a node reads the shards it is one of the
            // claimers of; with no live list it reads them all.
            if let Some((node, namespace)) = &self.placement
                && self.by_shard
                && !live.is_empty()
                && !shard_nodes(namespace, shard, live, self.claimers).contains(&node.as_str())
            {
                continue;
            }
            if let Ok(names) = self.store.registry().tenants(shard) {
                out.extend(names);
            }
        }
        out
    }
}

impl JobKind for PluginJobKind {
    type Item = Due;

    fn name(&self) -> &'static str {
        "plugin-job"
    }

    /// Lists the due jobs once a listing period: the registry's shards, and
    /// one read of each tenant's jobs; a pass between makes no request.
    fn collect(&self, now_ms: i64, live: &[&str]) -> Vec<Due> {
        let last = self.last.load(Ordering::Relaxed);
        if last != 0 && now_ms.saturating_sub(last) < self.every_ms {
            return Vec::new();
        }
        self.last.store(now_ms.max(1), Ordering::Relaxed);
        let now = u64::try_from(now_ms).unwrap_or(0);
        let mut seen: HashMap<(String, String), u64> = HashMap::new();
        let mut due = Vec::new();
        for tenant in self.tenants(live) {
            let Ok(jobs) = self.store.jobs(&tenant) else {
                continue;
            };
            for (id, interval_s) in jobs.entries() {
                let interval_ms = u64::from(interval_s).saturating_mul(1000).max(1);
                let slot = now.checked_div(interval_ms).unwrap_or(0);
                let key = (tenant.clone(), id.to_owned());
                let before = self.marks().get(&key).copied();
                seen.insert(key, slot);
                if before.is_some_and(|b| b < slot) {
                    due.push(Due {
                        tenant: tenant.clone(),
                        id: id.to_owned(),
                        slot,
                        interval_ms,
                    });
                }
            }
        }
        // Only what was seen is kept, so a deleted job's mark goes with it.
        // ALLOC: one entry for each job this node lists, the jobs a registry holds.
        *self.marks() = seen;
        due
    }

    fn tenant(&self, item: &Due) -> String {
        item.tenant.clone()
    }

    /// Claims the slot (one compare-and-swap) and, if this node wins it, calls
    /// the plugin.
    fn execute(&self, item: &Due, _now_ms: i64) {
        let claim = self
            .store
            .registry()
            .claim(&item.tenant, &item.id, item.slot, None);
        if !claim.is_ok_and(|c| c.won) {
            return;
        }
        let start = item.slot.saturating_mul(item.interval_ms);
        let run = JobRun {
            kind: self.kind.clone(),
            tenant: item.tenant.clone(),
            id: item.id.clone(),
            slot_start_ms: start,
            slot_end_ms: start.saturating_add(item.interval_ms),
        };
        // The answer is empty by the point's ceiling; a failure is the guard's
        // to count, and the breaker sees it.
        let _ = self
            .plugin
            .call(&item.tenant, "job_run", &encode_run(&run), 0, self.now);
    }

    /// A job listed and never run (the queue was full) is forgotten, so the
    /// next listing lists its slot again.
    fn release(&self, item: &Due) {
        self.marks().insert(
            (item.tenant.clone(), item.id.clone()),
            item.slot.saturating_sub(1),
        );
    }
}
