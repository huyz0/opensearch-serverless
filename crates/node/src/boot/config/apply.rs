//! What a node's variables set on the assembled node.

use std::time::Duration;

use super::NodeConfig;

pub(crate) fn assembly(config: &NodeConfig, partitioned: bool) -> crate::assemble::Config {
    use crate::boot::support::{address_bytes, apply_janitor_and_hibernation};
    let mut node = crate::assemble::Config::new(
        &config.base,
        &config.node_id,
        address_bytes(&config.node_id),
    );
    apply(config, &mut node);
    apply_janitor_and_hibernation(&mut node, config);
    if partitioned && !config.hand_back_explicit {
        node.hand_back = true;
    }
    node
}

#[test]
fn branch_hand_back_defaults_only_for_partitioned_sources() {
    use super::tests::{FS, lookup, with};
    let config = NodeConfig::from_lookup(lookup(FS)).unwrap();
    assert!(assembly(&config, true).hand_back);
    assert!(!assembly(&config, false).hand_back);
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_HAND_BACK", "false")]))).unwrap();
    assert!(!assembly(&off, true).hand_back);
}

/// Gives the assembled node what this node's variables set that it builds
/// from: the write limit and the page cache's disk tier.
pub(in crate::boot) fn apply(from: &NodeConfig, to: &mut crate::assemble::Config) {
    super::write_limit::apply(from, to);
    // Process-wide, as the engine's read advice is: once, before a shard opens.
    oss_reader::vector_warm::set_at_open(from.vector_warm_at_open);
    oss_cluster::placement::set_ramp_config(oss_cluster::placement::RampConfig {
        min_ms: from.reader_ramp.min.saturating_mul(1000),
        max_ms: from.reader_ramp.max.saturating_mul(1000),
    });
    oss_reader::painless_switch::set_native_compile(from.painless_native_compile);
    to.page_cache_disk = from.page_cache.as_ref().map(|d| (d.dir.clone(), d.bytes));
    to.local_copy.clone_from(&from.local_copy);
    to.page_cache_keep = from
        .page_cache
        .as_ref()
        .filter(|d| d.keep)
        .map(|_| super::page_cache::kept_identity(from));
    to.disk_hnsw_spill_bytes = from
        .page_cache
        .as_ref()
        .map_or(0, |d| d.disk_hnsw_spill_bytes);
    to.resident_page_bytes = from.tuning.resident_page_bytes;
    to.page_cache_eviction_chances = from.tuning.eviction_chances;
    to.page_cache_limits = from.tuning.limits;
    to.index_confirm_millis = from.index_confirm_millis;
    to.stock_identity.clone_from(&from.stock_identity);
    to.ebs_only = from.state_role.shards;
}

impl NodeConfig {
    /// How long a drain waits for the lease to lose the search role.
    pub fn drain_settle(&self) -> Duration {
        Duration::from_millis(self.drain_settle_millis)
    }
}
