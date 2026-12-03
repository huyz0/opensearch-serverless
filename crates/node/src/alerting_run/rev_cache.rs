//! What a scheduler keeps between refreshes so a registry that keeps change
//! counters is read for what moved: one read of each active shard, the
//! counters of a shard whose register moved, and the monitor index of each
//! tenant whose counter moved. A registry without counters is read as it
//! always was, every tenant's index each refresh.

use std::collections::HashMap;

use oss_format::{MonitorIndex, RegistryRevs};
use oss_meta::{MetaError, Monitors, ScheduleRegistry};

/// Every this many refreshes all tenants are re-read, whatever the counters
/// say, so a change a writer made without counting it (an older build, a
/// crash between a counter and its shard) is seen within this many.
const FULL_EVERY: u32 = 12;

/// A shard as last read.
struct Seen {
    generation: u64,
    revs: Option<RegistryRevs>,
}

/// The shards, counters and indexes of the last refresh.
#[derive(Default)]
pub(super) struct RevCache {
    visits: u32,
    shards: HashMap<usize, Seen>,
    indexes: HashMap<String, MonitorIndex>,
}

impl RevCache {
    /// The tenants to visit and whether each must be read again.
    #[cfg(test)]
    pub(super) fn plan(
        &mut self,
        registry: &ScheduleRegistry,
    ) -> Result<Vec<(String, bool)>, MetaError> {
        Ok(self
            .plan_with(registry, &|_| true)?
            .into_iter()
            .map(|(tenant, changed, _)| (tenant, changed))
            .collect())
    }

    /// `plan` over the shards `keep` accepts only, each tenant with the shard
    /// that holds it: a shard a node does not read costs it no request.
    pub(super) fn plan_with(
        &mut self,
        registry: &ScheduleRegistry,
        keep: &dyn Fn(usize) -> bool,
    ) -> Result<Vec<(String, bool, usize)>, MetaError> {
        self.visits = self.visits.wrapping_add(1);
        let full = self.visits.is_multiple_of(FULL_EVERY);
        let keeps = registry.keeps_revs();
        // ALLOC: one entry a tenant, once a refresh.
        let mut plan: Vec<(String, bool, usize)> = Vec::new();
        for shard in registry.visit_shards_in(keep)? {
            if !keep(shard) {
                continue;
            }
            if !keeps {
                plan.extend(
                    registry
                        .tenants(shard)?
                        .into_iter()
                        .map(|t| (t, true, shard)),
                );
                continue;
            }
            // The shard first, then its counters: a counter is never older
            // than the shard generation read before it.
            let (tenants, generation) = registry.tenants_at(shard)?;
            let before = self.shards.get(&shard);
            if !full && before.is_some_and(|s| s.generation == generation) {
                plan.extend(tenants.into_iter().map(|t| (t, false, shard)));
                continue;
            }
            let revs = registry.revs(shard)?.map(|(revs, _)| revs);
            for tenant in tenants {
                let now = revs.as_ref().and_then(|r| r.rev(&tenant));
                let was = before
                    .and_then(|s| s.revs.as_ref())
                    .and_then(|r| r.rev(&tenant));
                // A tenant with no counter is unknown, so it is read.
                plan.push((tenant, full || now.is_none() || now != was, shard));
            }
            self.shards.insert(shard, Seen { generation, revs });
        }
        // ALLOC: the names kept, at most the tenants planned.
        let names: std::collections::HashSet<&str> =
            plan.iter().map(|(t, _, _)| t.as_str()).collect();
        self.indexes.retain(|t, _| names.contains(t.as_str()));
        self.shards.retain(|s, _| keep(*s));
        Ok(plan)
    }

    /// The tenant's monitor index: read when `changed` or never read, else the
    /// one kept.
    pub(super) fn index(
        &mut self,
        monitors: &Monitors,
        tenant: &str,
        changed: bool,
    ) -> Result<MonitorIndex, MetaError> {
        if !changed && let Some(kept) = self.indexes.get(tenant) {
            return Ok(kept.clone());
        }
        let read = monitors.index()?;
        // ALLOC: one index a tenant, as many as are planned.
        self.indexes.insert(tenant.to_owned(), read.clone());
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use oss_blob::{BlobStore, Emulator};
    use oss_meta::ScheduleRegistry;

    use super::{FULL_EVERY, RevCache};

    fn store() -> Arc<dyn BlobStore> {
        Arc::new(Emulator::new(64 << 20, 1))
    }

    fn flags(plan: &[(String, bool)]) -> Vec<(&str, bool)> {
        let mut out: Vec<(&str, bool)> = plan.iter().map(|(t, c)| (t.as_str(), *c)).collect();
        out.sort_unstable();
        out
    }

    // docs/specs/job-framework slice 2b
    #[test]
    fn a_refresh_reads_again_only_the_tenants_whose_counter_moved() {
        let registry = ScheduleRegistry::new(store(), "b/").unwrap().with_revs();
        for t in ["a", "b", "c"] {
            registry.register(t).unwrap();
        }
        let mut cache = RevCache::default();
        // The first refresh has seen nothing, so every tenant is read.
        assert_eq!(
            flags(&cache.plan(&registry).unwrap()),
            [("a", true), ("b", true), ("c", true)]
        );
        // Nothing moved: nothing is read again.
        assert_eq!(
            flags(&cache.plan(&registry).unwrap()),
            [("a", false), ("b", false), ("c", false)]
        );
        // A change to one tenant that its shard does not show.
        registry.touch("b").unwrap();
        assert_eq!(
            flags(&cache.plan(&registry).unwrap()),
            [("a", false), ("b", true), ("c", false)]
        );
        // A tenant that joins is read, and the others are not.
        registry.register("d").unwrap();
        assert_eq!(
            flags(&cache.plan(&registry).unwrap()),
            [("a", false), ("b", false), ("c", false), ("d", true)]
        );
        // Every FULL_EVERY-th refresh reads everyone, whatever the counters say.
        let mut full = None;
        for visit in 5..=FULL_EVERY {
            let plan = cache.plan(&registry).unwrap();
            if visit == FULL_EVERY {
                full = Some(plan);
            } else {
                assert!(plan.iter().all(|(_, c)| !c), "visit {visit}");
            }
        }
        assert!(full.unwrap().iter().all(|(_, c)| *c));
    }

    // docs/specs/job-framework slice 2b
    #[test]
    fn a_registry_without_counters_is_read_in_full_every_refresh() {
        let registry = ScheduleRegistry::new(store(), "b/").unwrap();
        registry.register("a").unwrap();
        let mut cache = RevCache::default();
        for _ in 0..3 {
            assert_eq!(flags(&cache.plan(&registry).unwrap()), [("a", true)]);
        }
    }

    // docs/specs/job-framework slice 2b
    #[test]
    fn a_tenant_with_no_counter_is_read_whatever_the_shard_says() {
        let registry = ScheduleRegistry::new(store(), "b/").unwrap();
        registry.register("a").unwrap();
        // Counters were switched on after the tenant joined: it has none.
        let counting = ScheduleRegistry::new(store(), "b/").unwrap().with_revs();
        counting.register("z").unwrap();
        let mut cache = RevCache::default();
        let _ = cache.plan(&counting).unwrap();
        assert!(cache.plan(&counting).unwrap().iter().all(|(_, c)| !c));
    }

    // docs/specs/job-framework slice 9
    #[test]
    fn a_shard_lost_and_regained_is_read_again_in_full() {
        let registry = ScheduleRegistry::new(store(), "b/").unwrap().with_revs();
        registry.register("a").unwrap();
        let mut cache = RevCache::default();
        let first = cache.plan_with(&registry, &|_| true).unwrap();
        assert_eq!(first.len(), 1);
        assert!(first[0].1);
        let again = cache.plan_with(&registry, &|_| true).unwrap();
        assert!(!again[0].1, "nothing moved");
        let shard = again[0].2;
        let lost = cache.plan_with(&registry, &|s| s != shard).unwrap();
        assert!(lost.is_empty(), "a shard not kept is not visited");
        let back = cache.plan_with(&registry, &|_| true).unwrap();
        assert!(back[0].1, "a regained shard is read, not trusted");
    }
}
