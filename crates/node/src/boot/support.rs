//! The small reads and conversions a node start leans on.
mod fleet_tick;
mod ramp_feed;

pub(super) use fleet_tick::FleetTick;

use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, state::StateStore};
use oss_cluster::{LeaseClock, lease::Membership};
use oss_format::{NodeLease, NodeLogEpoch};
use oss_mem::MemoryBudget;
use oss_meta::DeleteMode;

use super::{BootError, NodeConfig, StoreChoice};
use crate::cluster_owner::IndexSource;
use crate::descriptor_routes::DescriptorRoutes;
use crate::meta_registers::MetaRegisters;
use crate::push_link::Leases;
use crate::writer::{LiveLeases, OrphanParts, OrphanTimer, Routes, TombstoneParts, TombstonePass};

/// The buffer a lease register is read through.
const LEASE_BUFFER: usize = 1 << 16;

/// A cluster failure as a boot error.
pub(crate) fn cluster<E: std::fmt::Display>(e: E) -> BootError {
    BootError::Cluster(e.to_string())
}

/// Registers the health, nodes and info routes on `assembled` over
/// `health`, and `_cluster/state` in a build that renders an index's
/// settings (the coordinator's), over `store`'s descriptors.
pub(super) fn health_routes(
    assembled: crate::assemble::Assembled,
    health: Arc<crate::health_route::StoreHealth>,
    (store, assembly): (&Arc<dyn BlobStore>, &crate::assemble::Config),
    (config, client): (&NodeConfig, &oss_transport::client::Client),
) -> Result<crate::assemble::Assembled, crate::assemble::AssembleError> {
    let node = (
        config.node_id.as_str(),
        config.cluster.as_str(),
        config.http,
    );
    let assembled = assembled.with_health(
        Arc::clone(&health) as _,
        node,
        node_io(config, client.traffic()),
        assembly.live.stock_warnings(),
    )?;
    #[cfg(feature = "coordinator")]
    return assembled.with_cluster_state((store, assembly), health, &config.cluster);
    #[cfg(not(feature = "coordinator"))]
    {
        let _ = (store, assembly, health);
        Ok(assembled)
    }
}

/// The store `choice` names.
pub(crate) fn store_of(choice: &StoreChoice) -> Result<Arc<dyn BlobStore>, BootError> {
    super::seams::BLOB_STORE
        .build(choice.name(), choice)
        .map_err(|e| BootError::Config(format!("store: {e}")))
}

/// A process's first write-log epoch: above every epoch its lease names and
/// no lower than the clock in milliseconds, so no number is used twice once
/// a lease forgot its epochs or was pruned (a leftover blob at a reused
/// number reads as a taken slot, and a successor could fence above it and
/// miss writes below). A process uses at most one number a millisecond, so
/// a clash needs this clock behind by more than the earlier process lived
/// plus the gap since.
pub(crate) fn next_epoch(epochs: &[NodeLogEpoch], clock_millis: i64) -> u64 {
    let highest = epochs.iter().map(|e| e.epoch).max().unwrap_or(0);
    let above = u64::try_from(highest).unwrap_or(0).saturating_add(1);
    above.max(u64::try_from(clock_millis).unwrap_or(0))
}

/// The write-log epochs the lease register of `node_id` names; none when
/// there is no register.
pub(super) fn earlier_epochs(
    store: &dyn StateStore,
    base: &str,
    node_id: &str,
) -> Result<Vec<NodeLogEpoch>, BootError> {
    let key = oss_format::lease_key(base, node_id).map_err(cluster)?;
    // ALLOC: one buffer, once a node.
    let mut buf = vec![0u8; LEASE_BUFFER];
    let Some(read) = store.read(&key, &mut buf).map_err(cluster)? else {
        return Ok(Vec::new());
    };
    let bytes = buf.get(..read.len).unwrap_or_default();
    NodeLease::parse(bytes)
        .map(|lease| lease.node_log)
        .map_err(cluster)
}

/// The six bytes time-based ids are made with: from the node id, so two
/// nodes do not make one id.
pub(super) fn address_bytes(node_id: &str) -> [u8; 6] {
    let h = oss_cluster::placement::murmur3(&[node_id]).to_be_bytes();
    let g = oss_cluster::placement::murmur3(&[node_id, "#"]).to_be_bytes();
    [h[0], h[1], h[2], h[3], g[0], g[1]]
}

/// The pass that removes the tombstones of deleted indexes, which the one
/// node ranked to sweep runs once every `OSS_TOMBSTONE_SWEEP_MS`.
pub(super) fn tombstone_pass(
    (config, registers): (&NodeConfig, &MetaRegisters),
    store: &Arc<dyn BlobStore>,
    budget: &MemoryBudget,
    clock: Arc<dyn LeaseClock>,
) -> TombstonePass {
    let proving = Arc::clone(store);
    let base = config.base.clone();
    TombstonePass::new(
        TombstoneParts {
            store: Arc::clone(store),
            registers: registers.clone(),
            base: config.base.clone(),
            node_id: config.node_id.clone(),
            budget: budget.clone(),
            buffer_bytes: LEASE_BUFFER,
            every_millis: i64::try_from(config.tombstone_sweep_millis).unwrap_or(i64::MAX),
            probe: Box::new(move || DeleteMode::probe(proving.as_ref(), &base)),
        },
        Box::new(move || clock.now_millis()),
    )
}

/// The leases this node holds, for the forwarder.
#[derive(Clone)]
pub(crate) struct Held(pub(crate) Arc<Membership>);

impl Leases for Held {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.current()
    }
}

impl IndexSource for DescriptorRoutes {
    fn index(&self, name: &str) -> Option<oss_writer::bulk::IndexInfo> {
        Routes::index(self, name)
    }

    fn cached(&self, name: &str) -> Option<oss_writer::bulk::IndexInfo> {
        Routes::cached(self, name)
    }

    fn resolve(
        &self,
        name: &str,
        purpose: oss_writer::bulk::Purpose,
    ) -> Result<Option<oss_writer::bulk::IndexInfo>, oss_rest::Exception> {
        Routes::resolve(self, name, purpose)
    }
}

/// How long a bucket member stays a candidate before the sweep takes it out:
/// far longer than a create takes between its join and its descriptor.
const BUCKET_MEMBER_GRACE_MILLIS: i64 = 3_600_000;

/// How long after its writer's lease lapsed a head naming a gone
/// incarnation is left: far longer than a lease lives.
const HEAD_GRACE_MILLIS: i64 = 3_600_000;

/// The orphan-shard sweep, which the one node ranked to sweep runs once every
/// `OSS_ORPHAN_SLICE_MS`; nothing for a budget of 0.
pub(super) fn orphan_sweep(
    (config, registers): (&NodeConfig, &MetaRegisters),
    store: &Arc<dyn BlobStore>,
    budget: &MemoryBudget,
    clock: Arc<dyn LeaseClock>,
    dry_run: bool,
    buckets: Option<Arc<crate::writer::BucketWiring>>,
    live: Arc<LiveLeases>,
) -> Option<OrphanTimer> {
    OrphanTimer::spawn(
        OrphanParts {
            store: Arc::clone(store),
            registers: registers.clone(),
            base: config.base.clone(),
            node_id: config.node_id.clone(),
            budget: budget.clone(),
            slice: config.orphan_slice_budget,
            every: Duration::from_millis(config.orphan_slice_millis),
            dry_run,
            clock: Arc::new(move || u64::try_from(clock.now_millis()).unwrap_or(0)),
            buckets,
            bucket_grace_millis: BUCKET_MEMBER_GRACE_MILLIS,
            register_slice: config.orphan_register_slice_budget,
            head_grace_millis: HEAD_GRACE_MILLIS,
        },
        live,
    )
}

/// The members the dead-log thread sets, also given to creates that check
/// every node serves `ebs` indices.
pub(super) fn live_members(node: &mut crate::assemble::Config) -> Arc<LiveLeases> {
    let live = Arc::new(LiveLeases::default());
    node.fleet = Some(Arc::clone(&live));
    live
}

/// The janitor's rhythm and switch and the hibernation threshold, from the
/// node's configuration.
pub(super) fn apply_janitor_and_hibernation(
    node: &mut crate::assemble::Config,
    config: &NodeConfig,
) {
    node.hibernate_after_millis = config.hibernate_after_millis;
    node.give_back_after_millis = config.give_back_after_millis;
    node.max_shards = config.max_shards;
    node.evict_after_millis = config.evict_after_millis;
    node.hand_off = config.hand_off;
    node.hand_back = config.hand_back;
    node.commit_checkpoint_millis = config.commit_checkpoint_millis;
    node.commit_logged = config.commit_logged;
    node.node_packs = config.node_packs;
    node.copy_gates = config.publish_after_copies.is_some();
    node.merge = config.merge.clone();
    node.geo = config.geo.fields;
    node.geo_max_buckets = config.geo.max_buckets;
    node.geo_max_download_bytes = config.geo.max_download_bytes;
    node.geo_tick_secs = config.geo.tick_secs;
    node.ml_agent = crate::ml_route::AgentLimits {
        max_steps: config.ml_agent.max_steps,
        max_calls: config.ml_agent.max_calls,
        max_tokens: config.ml_agent.max_tokens,
    };
    node.live.start_from(config);
    node.sql_size_limit = config.sql_bounds.size_limit;
    node.sql_max_request_bytes = config.sql_bounds.max_request_bytes;
    node.sql_max_buckets = config.sql_bounds.max_buckets;
    node.plugins_grpc = config.plugins.grpc;
    node.plugins_native = config.plugins.native;
    node.plugins_native_stuck = config.plugins.native_stuck;
    node.ltr_max_window = config.ltr_bounds.max_window;
    node.ltr_cache_ttl_secs = config.ltr_bounds.cache_ttl_secs;
    node.ltr_cache_bytes = config.ltr_bounds.cache_bytes;
    node.script_cache_ttl_secs = config.script_cache_ttl_secs;
    node.security = config.security;
    node.security_admin.clone_from(&config.security_admin);
    node.security_jwt.clone_from(&config.security_jwt);
    node.security_ldap.clone_from(&config.security_ldap);
    node.security_saml.clone_from(&config.security_saml);
    node.security_front.clone_from(&config.security_front);
    node.security_refresh_millis = config.security_refresh_millis;
    node.security_audit.clone_from(&config.security_audit);
    node.evict_headroom_percent = config.evict_headroom_percent;
    node.pinned_indexes.clone_from(&config.pinned_indexes);
    node.janitor_every = Duration::from_millis(config.janitor_every_millis);
    node.sweep.dry_run = config.janitor_dry_run;
    node.janitor_checkpoints = config.janitor_checkpoints;
    super::config::snapshots::apply(config, node);
    super::config::replication::apply(config, node);
    super::config::authoring::apply(config, node);
    super::config::plugin_policy::apply(config, node);
    node.plugin_upstreams.clone_from(&config.plugin_upstreams);
    node.plugin_max_request_bytes = config.plugin_max_request_bytes;
    node.plugin_timeout = Duration::from_millis(config.plugin_timeout_millis);
    node.plugin_hint_gap = Duration::from_millis(config.plugin_hint_gap_millis);
}

/// The writer of the node's lease: it says what the node holds and stops
/// saying it serves searches once it drains.
pub(crate) fn lease_writer(
    membership: &Arc<Membership>,
    lease: NodeLease,
    load: &Arc<crate::writer::LoadReport>,
    readiness: &Arc<crate::lifecycle::Readiness>,
) -> Box<dyn oss_writer::log::LeaseWrite> {
    let weak = Arc::downgrade(membership);
    load.renew_with(Box::new(move || {
        if let Some(m) = weak.upgrade() {
            m.request_renewal();
        }
    }));
    Box::new(
        crate::writer::MembershipLeaseWrite::new(Arc::clone(membership), lease)
            .with_load(Arc::clone(load))
            .with_readiness(Arc::clone(readiness)),
    )
}

/// The lease this node first describes itself with.
pub(crate) fn own_lease(
    config: &NodeConfig,
    ephemeral: &str,
    advertise: &str,
    inherited: &[NodeLogEpoch],
) -> NodeLease {
    let mut lease = NodeLease::new(&config.node_id, ephemeral, advertise, 0);
    lease.version = Some(format!(
        "{}{}",
        crate::read_forward::BUILD_PREFIX,
        env!("CARGO_PKG_VERSION")
    ));
    // A node serves `ebs` indices only where it writes the quorum log.
    lease.caps.ebs = config.quorum_log.is_some_and(|q| q.writes);
    lease.caps.stock_route = crate::role::ROUTES_STOCK;
    lease.set_roles(config.roles.iter().map(|r| (*r).to_owned()));
    lease.set_zone(config.zone.clone());
    lease.node_log = inherited.to_vec();
    lease
}

/// The bucket wiring, only when `serverless.buckets.enabled` is on.
pub(super) fn bucket_wiring(
    (config, registers): (&NodeConfig, &MetaRegisters),
    store: &Arc<dyn BlobStore>,
    descriptors: &Arc<oss_meta::DescriptorStore>,
    clock: &Arc<dyn LeaseClock>,
) -> Result<Option<Arc<crate::writer::BucketWiring>>, BootError> {
    use oss_writer::bucket::settings;
    if !config.buckets_enabled {
        return Ok(None);
    }
    let defaults = &oss_types::settings::Empty;
    let bad = |e: oss_types::settings::SettingError| BootError::Config(format!("buckets: {e}"));
    let write = settings::manifest_write(defaults).map_err(bad)?;
    let limits = settings::limits(defaults).map_err(bad)?;
    Ok(Some(Arc::new(crate::writer::BucketWiring::new(
        registers,
        Arc::clone(store),
        &config.base,
        Arc::clone(descriptors),
        Arc::clone(clock),
        write,
        limits,
    ))))
}

/// The shard head store, routing bucketed members when the wiring is built.
pub(crate) fn head_store(
    (config, registers): (&NodeConfig, &MetaRegisters),
    store: &Arc<dyn BlobStore>,
    clock: &Arc<dyn LeaseClock>,
    oracle: &Arc<oss_cluster::LivenessOracle>,
    buckets: Option<&Arc<crate::writer::BucketWiring>>,
) -> Result<Arc<oss_cluster::heads::ShardHeadStore>, BootError> {
    let mut heads = (registers.heads(
        Arc::clone(store),
        &config.base,
        (Arc::clone(clock), config.lease_ttl_millis),
        Arc::clone(oracle),
    ))
    .map_err(cluster)?;
    if let Some(buckets) = buckets {
        heads = heads.with_bucket_heads(buckets.heads());
    }
    Ok(Arc::new(heads))
}

/// The ledger and classifier of `config`'s store usage, when it is on.
pub(super) fn usage_of(
    store: Arc<dyn BlobStore>,
    config: &NodeConfig,
) -> (Arc<dyn BlobStore>, Option<Arc<oss_blob::usage::Ledger>>) {
    if !config.store_usage {
        return (store, None);
    }
    let ledger = Arc::new(oss_blob::usage::Ledger::new(config.store_usage_max_indices));
    let classifier = Arc::new(KeyOwner(config.base.clone())); // ALLOC: one name, at start.
    let wrapped = oss_blob::UsageStore::new(
        oss_blob::Shared::new(store),
        Arc::clone(&ledger),
        classifier,
    );
    (Arc::new(wrapped), Some(ledger))
}

/// Names the index a key of this deployment belongs to.
struct KeyOwner(String);

impl oss_blob::usage::Classifier for KeyOwner {
    fn index_of<'a>(&self, key: &'a str) -> Option<&'a str> {
        oss_format::index_of_key(&self.0, key)
    }
}

/// `opener`, reading a bucket member's commit from its bucket when the
/// buckets switch is on.
pub(super) fn with_member_commits(
    opener: crate::writer::HeadOpener,
    buckets: Option<&Arc<crate::writer::BucketWiring>>,
) -> crate::writer::HeadOpener {
    match buckets {
        Some(buckets) => {
            let reader = Arc::clone(buckets);
            opener.with_member_commits(Arc::new(move |bucket, uuid| {
                reader.member_commit(bucket, uuid)
            }))
        }
        None => opener,
    }
}

/// `opener`, running the analyzer modules an index pins when the node has
/// the runtime and a pool for it. Without either the opener refuses a
/// pinned index and never serves it with the built-in analyzer.
pub(super) fn with_extension_modules(
    opener: crate::writer::HeadOpener,
    config: &NodeConfig,
    store: &Arc<dyn BlobStore>,
    budget: &MemoryBudget,
) -> crate::writer::HeadOpener {
    #[cfg(feature = "extensions")]
    if budget.limit(oss_mem::Pool::Extensions) > 0 {
        let source = crate::extension_modules::ModuleSource::new(
            Arc::clone(store),
            &config.base,
            crate::extension_host::host(),
            budget.clone(),
            config.extensions_replay_factor,
        );
        return opener.with_modules(Arc::new(source));
    }
    let _ = (config, store, budget);
    opener
}

/// `log`, its PUTs shared among the indices in them when store usage is on.
pub(super) fn shared_in(
    log: oss_writer::log::NodeLogStore,
    ledger: Option<&Arc<oss_blob::usage::Ledger>>,
) -> oss_writer::log::NodeLogStore {
    match ledger {
        Some(ledger) => log.with_usage(Arc::clone(ledger)),
        None => log,
    }
}

/// A node's readiness: warming from its peers' hot pages when the config asks
/// for it, ready at once otherwise.
pub(super) fn readiness_for(config: &NodeConfig) -> crate::lifecycle::Readiness {
    let warm = config
        .page_cache
        .as_ref()
        .is_some_and(|tier| tier.warm.is_some());
    let readiness = if warm {
        crate::lifecycle::Readiness::warming()
    } else {
        crate::lifecycle::Readiness::new()
    };
    let readiness = readiness.stamping_ramp(config.reader_ramp.max > 0);
    mark_disk(&readiness, config);
    readiness
}

/// Watches the node's local-copy disk through a mark beside its copies,
/// when it keeps any, so `readiness` sees the disk lost.
pub(crate) fn mark_disk(readiness: &crate::lifecycle::Readiness, config: &NodeConfig) {
    if let Some(copies) = &config.local_copy {
        match crate::lifecycle::disk_mark::DiskMark::claim(&copies.dir) {
            Ok(mark) => {
                oss_obs::info!("local-copy disk marked", id = mark.id());
                let _ = readiness.set_disk_mark(mark);
            }
            Err(e) => oss_obs::warn!(
                "local-copy disk: no mark, so a lost disk is not seen by readiness",
                why = &e.to_string()
            ),
        }
    }
}

pub(crate) use super::limits::{INCARNATION_WINDOW, READ_BUFFER, REPLAY_BUFFER};

/// What `_nodes/stats` measures: the directory a file store keeps its blobs in
/// and what `traffic` counts.
fn node_io(
    config: &NodeConfig,
    traffic: &Arc<oss_transport::traffic::Traffic>,
) -> crate::nodes_route::io::NodeIo {
    use crate::nodes_route::io::{NodeIo, TransportCounts};
    let io = match &config.store {
        StoreChoice::Fs { root } => NodeIo::default().with_fs_path(root),
        StoreChoice::S3 { .. } => NodeIo::default(),
    };
    let traffic = Arc::clone(traffic);
    io.with_transport(Arc::new(move || {
        let c = traffic.counts();
        TransportCounts {
            server_open: c.server_open as u64,
            outbound: c.outbound as u64,
            rx_count: c.rx_count,
            rx_bytes: c.rx_bytes,
            tx_count: c.tx_count,
            tx_bytes: c.tx_bytes,
        }
    }))
}

#[cfg(test)]
#[path = "support_tests.rs"]
mod tests;
