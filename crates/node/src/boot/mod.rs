//! A node started from configuration: its store, memory, lease, write log
//! and roles, assembled and listening.
//!
//! Spec: docs/specs/node-boot/SPEC.md. The lease is liveness only: the shard
//! head's conditional write is what fences a writer, so a late renewal can
//! cost a handover and never a write.

mod ad_loop;
mod alerting_loop;
mod async_search;
mod config;
mod copy_confirm;
mod edge;
mod error;
mod follow;
pub mod heartbeat;
mod hints;
mod ip2geo_loop;
mod ism_loop;
mod join;
mod limits;
mod loops;
mod node_impl;
mod pack_collect;
pub mod persisted;
mod placement;
mod provider;
mod push_wiring;
mod reaping;
mod renew;
mod retire;
mod search_shard;
mod support;
mod tail;
mod tasks;
pub(crate) mod transport;

use std::{net::TcpListener, sync::Arc, time::Duration, time::Instant};

use oss_cluster::heads::ShardHeadStore;
use oss_cluster::transport_secret::{CachedTransportSecrets, TransportSecretStore};
use oss_cluster::{
    EarlyRevoke, LeaseClock, LeaseConfig, LivenessOracle, Membership, SystemClock, TcpProbe,
};
use oss_mem::MemoryBudget;
use oss_meta::{ChangeStripes, DeleteMode, DescriptorStore};
use oss_transport::actions::{read::GET_ACTION, write::BULK_ACTION};
use oss_transport::auth::{AuthConfig, Authenticator};
use oss_transport::server::Server as TransportServer;
use oss_writer::log::{LeaseKeeper, NodeLogCommitter, NodeLogStore};

use crate::assemble::{self, Config, Running, Writer};
use crate::writer::{
    DeadLogParts, DeadMailbox, DeadSnapshot, DescriptorIncarnation, HeadAdmission, HeadOpener,
    OrphanTimer, ShardNames, ShardOpener, Takeover,
};
use crate::{cluster_owner::ClusterRoutes, descriptor_routes::DescriptorRoutes, usage_route};
use crate::{forward::BulkForwarder, read_forward::GetForwarder, state_role::group_backend};
use crate::{handlers::Registry, health_route::StoreHealth, index_cache::IndexCache};

pub(crate) use config::WRITE_BUFFER_PERCENT;
pub use config::{MIN_MEMORY_BYTES, NodeConfig, StoreChoice, commits::Logged};
pub use error::BootError;
use pack_collect::collect_packs;
use renew::{Cadence, Renewal};
pub use retire::{Retired, retire_within, within};
use support::{
    Held, INCARNATION_WINDOW, REPLAY_BUFFER, REPLAY_CAPACITY, address_bytes, cluster,
    earlier_epochs, store_of, usage_of,
};

/// The most members a node's membership view holds.
const MAX_MEMBERS: usize = 1024;
/// The buffer a descriptor, a head or a lease is read through.
const READ_BUFFER: usize = 1 << 20;

/// A node running: dropping it stops its servers and renewal and releases its lease.
pub struct Node {
    edge: edge::Front,
    running: Option<Running>,
    transport: Option<TransportServer>,
    renewal: Option<Renewal>,
    dead_logs: Option<Renewal>,
    orphan_sweep: Option<OrphanTimer>,
    pack_collect: Option<Renewal>,
    /// The loops that run due scheduled work, dropped in order.
    loops: Vec<Renewal>,
    provider_loop: Option<Renewal>,
    following: Option<follow::Following>,
    hooks: Option<(oss_meta::ChangeHookGuard, oss_meta::PluginStateGuard)>,
    membership: Arc<Membership>,
    farewell: join::Farewell,
    node_id: String,
    /// This process's ephemeral id, which a signed call to it names.
    ephemeral: String,
    /// Whether dropping the node leaves its lease to lapse, as a kill does.
    crashed: bool,
}

/// Starts a node from `config`: enrols its lease, builds its write log and
/// roles, and listens on the configured HTTP address.
///
/// # Errors
///
/// A [`BootError`] naming what could not be set up.
pub fn start(config: &NodeConfig) -> Result<Node, BootError> {
    config.plugins.apply_registry_defaults();
    let (store, usage) = usage_of(store_of(&config.store)?, config);
    let ramp_ledger = usage.clone();
    let budget = MemoryBudget::new(
        &config
            .budget()
            .map_err(|e| BootError::Config(e.to_string()))?,
    );
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let membership = Arc::new(
        Membership::new(
            Arc::clone(&store),
            &config.base,
            Arc::clone(&clock),
            LeaseConfig {
                ttl_millis: config.lease_ttl_millis,
                max_members: MAX_MEMBERS,
                conditional_deletes: false,
            },
        )
        .map_err(cluster)?,
    );
    membership.set_takeover_probe(config.early_revoke);
    let ephemeral = format!("{:x}-{:x}", clock.now_millis(), std::process::id());
    // The epochs an earlier process left in this node's lease: written above, named in every lease.
    let inherited = earlier_epochs(store.as_ref(), &config.base, &config.node_id)?;
    let first_epoch = inherited
        .iter()
        .map(|e| u64::try_from(e.epoch).unwrap_or(0))
        .max()
        .map_or(1, |m| m.saturating_add(1));

    // The transport listens before the lease names its address; its answers wait for the roles.
    let secrets = TransportSecretStore::new(Arc::clone(&store), &config.base, Arc::clone(&clock))
        .map_err(cluster)?;
    let auth = Arc::new(Authenticator::new(
        AuthConfig {
            identity: oss_transport::auth::identity(&config.node_id, &ephemeral),
            window_millis: limits::auth_window_millis(config.lease_ttl_millis),
            replay_capacity: REPLAY_CAPACITY,
        },
        Arc::new(CachedTransportSecrets::new(
            secrets,
            config.lease_ttl_millis,
        )),
        {
            let clock = Arc::clone(&clock);
            Arc::new(move || clock.now_millis())
        },
    ));
    let late = transport::Late::default();
    let late_get = transport::Late::default();
    let late_slots = (late.slot(), late_get.slot());
    let (client, tap) = crate::cost_tap::client(config.zone.as_deref(), budget.clone());
    let group = group_backend(
        &config.state_role.group,
        (&membership, &clock, &client, &auth),
    );
    let (cost, plugin_state) = crate::cost_stats::start(tap, &store, group);
    let mut registry = Registry::new(Arc::clone(&auth));
    let push_slots = push_wiring::register(&mut registry)?;
    registry.add(BULK_ACTION, late).map_err(cluster)?;
    registry.add(GET_ACTION, late_get).map_err(cluster)?;
    let late_tasks_slot = tasks::register(&mut registry)?;
    let placement_slots = placement::register(&mut registry)?;
    let threshold_slot = ism_loop::register_threshold(&mut registry)?;
    let late_search = async_search::register(&mut registry)?;
    let joined = join::register(&mut registry, &membership, (&client, &auth, config))?;
    let hints = hints::register(&mut registry).map_err(cluster)?;
    let shard_action = search_shard::register(&mut registry, config)?;
    let confirm = copy_confirm::register(&mut registry, config, &budget, &cost)?;
    let mut handlers = registry.into_handlers();
    let tail_slots = tail::Slots::list(&mut handlers);
    let transport_server = TransportServer::bind(
        config.transport,
        copy_confirm::with_lane(
            config,
            transport::server_config(config, &ephemeral, MAX_MEMBERS),
        ),
        budget.clone(),
        handlers,
    )
    .map_err(|e| BootError::Bind(format!("{}: {e}", config.transport)))?;
    let advertise = config
        .advertise
        .clone()
        .unwrap_or_else(|| transport_server.address().to_string());
    let lease = support::own_lease(config, &ephemeral, &advertise, &inherited);
    let oracle = Arc::new(LivenessOracle::new(Arc::clone(&membership)));
    let descriptors = Arc::new(
        DescriptorStore::new(Arc::clone(&store), &config.base, DeleteMode::Tombstone)
            .map_err(cluster)?,
    );
    let buckets = support::bucket_wiring(config, &store, &descriptors, &clock)?;
    let heads = support::head_store(config, &store, &clock, &oracle, buckets.as_ref())?;
    let names = Arc::new(ShardNames::default());
    let log = NodeLogStore::new(Arc::clone(&store), &config.base, &config.node_id)
        .map(|log| support::shared_in(log, usage.as_ref()))
        .map_err(cluster)?;
    let mut lease_for_enrolment = lease.clone();
    // What the lease tells peers this node holds; the renewal thread keeps it.
    let load = Arc::new(crate::writer::LoadReport::default());
    let readiness = Arc::new(support::readiness_for(config));
    let keeper = Arc::new(LeaseKeeper::new(
        support::lease_writer(&membership, lease, &load, &readiness),
        log.clone(),
        inherited,
    ));
    let parts = copy_confirm::WriterParts::of(config, &log, (&heads, &names, &ephemeral));
    load.set_quorum_log(parts.is_some());
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        first_epoch,
        Box::new(Arc::clone(&keeper)),
        Box::new(HeadAdmission::new(
            Arc::clone(&heads),
            Arc::clone(&names),
            &config.node_id,
            &ephemeral,
        )),
        config::write_limit::log_window::committer(config),
    ));
    let takeover = Takeover::from_leases(
        Arc::clone(&store),
        &config.base,
        &config.node_id,
        i64::try_from(first_epoch).unwrap_or(i64::MAX),
        REPLAY_BUFFER,
    );
    // The take pass reads a dead node's log through the opener's predecessors.
    let predecessors = Arc::clone(&takeover.predecessors);
    let confirm = confirm.with_writer(parts.map(|p| p.reading(Arc::clone(&predecessors))));
    let opener = HeadOpener::new(
        Arc::clone(&heads),
        Arc::clone(&descriptors),
        Arc::clone(&store),
        &config.base,
        &config.node_id,
        &ephemeral,
        READ_BUFFER,
    )
    .with_takeover(takeover)
    .with_open_from_logged(config.commit_logged.opens());
    let opener = support::with_member_commits(opener, buckets.as_ref());
    let opener = support::with_extension_modules(opener, config, &store, &budget);
    // One cache of the indexes this node reads, shared by every route.
    let index_cache = if config.index_confirm_millis == 0 {
        None
    } else {
        Some(Arc::new(IndexCache::new(
            ChangeStripes::new(Arc::clone(&store), &config.base).map_err(cluster)?,
            Duration::from_millis(config.index_confirm_millis),
            Box::new(std::time::Instant::now),
        )))
    };
    let descriptor_routes = || -> Result<DescriptorRoutes, BootError> {
        let routes = DescriptorRoutes::new(
            DescriptorStore::new(Arc::clone(&store), &config.base, DeleteMode::Tombstone)
                .map_err(cluster)?,
            READ_BUFFER,
        );
        Ok(match &index_cache {
            Some(cache) => routes.with_cache(Arc::clone(cache)),
            None => routes,
        })
    };
    // A write another node owns goes to it over the transport; a refused
    // connect revokes the owner's lease early (`OSS_LEASE_EARLY_REVOKE`).
    let forwarder = BulkForwarder::new(
        Arc::clone(&client),
        Arc::clone(&auth),
        Held(Arc::clone(&membership)),
        Arc::new(EarlyRevoke::new(
            Arc::clone(&membership),
            Arc::new(TcpProbe::default()),
            config.early_revoke,
        )),
        Arc::clone(&clock),
    );
    let reads = GetForwarder::new(
        Arc::clone(&client),
        Arc::clone(&auth),
        Held(Arc::clone(&membership)),
    );
    let routes = ClusterRoutes::new(
        descriptor_routes()?,
        Held(Arc::clone(&membership)),
        forwarder,
        &config.node_id,
    )
    .with_reads(Arc::new(reads))
    .with_departed(Arc::clone(&joined.1));
    let writer = Writer {
        committer: Arc::clone(&committer),
        routes: Arc::new(routes),
        // A node without `ingest` opens no shard.
        opener: config
            .takes_writes()
            .then(|| Arc::new(opener) as Arc<dyn ShardOpener>),
        names: Some(Arc::clone(&names)),
        incarnation: Some((
            Arc::new(DescriptorIncarnation::new(Arc::clone(&descriptors))),
            INCARNATION_WINDOW,
        )),
        buckets: buckets.clone(),
    };
    let mut node_config = Config::new(
        &config.base,
        &config.node_id,
        address_bytes(&config.node_id),
    );
    config::apply::apply(config, &mut node_config);
    node_config.quorum_writes = config.quorum_log.is_some_and(|q| q.writes);
    // The secret the front and the server share when client certificates are verified.
    let edge_secret = config
        .edge
        .client_ca
        .is_some()
        .then(edge::fresh_secret)
        .transpose()?;
    node_config.trusted_secret.clone_from(&edge_secret);
    support::apply_janitor_and_hibernation(&mut node_config, config);
    // The members the dead-log thread last saw: the reclaim drain and the sweeps run on one.
    let live_members = support::live_members(&mut node_config);
    node_config.plugin_topics = hints.topics.clone();
    node_config.reclaim_gate = Some(crate::drain_gate::DrainGate::new({
        let live = Arc::clone(&live_members);
        let node_id = config.node_id.clone();
        move || live.designated("reclaim-drain", &node_id)
    }));
    let health = Arc::new(StoreHealth::new(
        Arc::clone(&membership),
        oracle,
        ShardHeadStore::new(
            Arc::clone(&store),
            &config.base,
            Arc::clone(&clock),
            config.lease_ttl_millis,
            Arc::new(LivenessOracle::new(Arc::clone(&membership))),
        )
        .map_err(cluster)?,
        DescriptorStore::new(Arc::clone(&store), &config.base, DeleteMode::Tombstone)
            .map_err(cluster)?,
        Arc::clone(&clock),
    ));
    let mut assembled = assemble::assemble(&node_config, Arc::clone(&store), &budget, writer)
        .and_then(|a| support::health_routes(a, health, (&store, &node_config), config))
        .and_then(|a| a.with_lifecycle(Arc::clone(&readiness), config.drain_settle()))
        .map(|a| crate::search_queue::install(a, config))
        .and_then(|a| usage_route::attach(a, usage, config, &clock, &budget))
        .map_err(BootError::Assemble)?;
    assembled.cost.set(cost).ok();
    if let Some(buckets) = &buckets {
        buckets.register_open(&config.node_id, Arc::clone(&assembled.role));
    }
    tail::wire(
        &mut assembled,
        config,
        &tail_slots,
        (&client, &auth, &readiness),
        &membership,
        Arc::clone(&clock),
        Arc::clone(&store),
    )?;
    let following = follow::start(&assembled, &node_config, Arc::clone(&store), config, &load)?;
    hints.follow(&following, &assembled.search);
    transport::wire_bulk_get(&assembled, &late_slots, config, &descriptor_routes)?;
    tasks::wire(&assembled, &late_tasks_slot, &client, &auth, &membership);
    tasks::limits(&assembled, config);
    placement::wire(&assembled, &placement_slots, &config.node_id);
    async_search::wire(&assembled, &late_search, &client, &auth, &membership);
    search_shard::wire_layouts(&assembled.search, descriptor_routes()?);
    shard_action.install(&assembled.role, &assembled.search, config, &budget);
    let held_readers = push_wiring::wire_commit_push(
        &assembled,
        (&push_slots, &threshold_slot),
        (&client, &auth),
        &membership,
        config,
        &joined.1,
    )?;
    // Enrolled last: a peer that sees the lease can reach everything it names.
    // A node still warming enrols without the search role, as its renewals do.
    readiness.stamp(&mut lease_for_enrolment);
    load.stamp(&mut lease_for_enrolment);
    membership.renew(&lease_for_enrolment).map_err(cluster)?;
    // Claimed only by a process holding its node's lease: renew refuses a duplicate.
    let (live, held) = (following.live(), (config, ephemeral.as_str(), &store));
    let at = (&membership, &readiness, &clock, (&client, &auth, live));
    let repairing = copy_confirm::wire(&confirm, &assembled, held, at)?;
    shard_action.age.mark();
    let (probe, change_hook) = hints::start(&hints, &client, &auth, &membership, config, &store);
    let view = renew::view_source(config, (&client, &auth), &membership, following.live());
    let beat = (config, &following, &assembled);
    let pinging = heartbeat::start(&membership, &client, &auth, beat)?;
    let farewell = join::announce(&membership, client, &auth, &config.node_id, &ephemeral)?;
    let listener = TcpListener::bind(config.http)
        .map_err(|e| BootError::Bind(format!("{}: {e}", config.http)))?;
    let role = Arc::clone(&assembled.role);
    let fleet = support::FleetTick::new(&role, load, &clock, config)
        .with_ramp(&readiness, ramp_ledger.as_ref());
    let mut loops = loops::start(
        (&node_config, config, &assembled),
        (&store, &membership, &clock),
        &hints.schedules,
        &threshold_slot,
    );
    loops.extend(probe.into_iter().chain(pinging));
    loops.extend(held_readers.into_iter().chain(repairing));
    let events = assembled.events.clone();
    let running = assembled
        .start(listener, config.rest_config(), &budget)
        .map_err(BootError::Assemble)?;
    let edge = edge::start(config, &running, &budget, edge_secret.as_deref())?;
    // Dead nodes naming log epochs come from each renewal's refresh; a thread of its own collects them.
    let mailbox = Arc::new(DeadMailbox::default());
    let posting = Arc::clone(&mailbox);
    let renewing = Arc::clone(&membership);
    let proactive = reaping::takeover(config, &membership, Arc::clone(&role), &predecessors);
    let taking_clock = Arc::clone(&clock);
    let mut cadence = Cadence::new(config.renew_every(), config.refresh_every(), Instant::now());
    let renewal = Renewal::spawn(cadence.tick_every(), move || {
        let now = Instant::now();
        if renew::due(&mut cadence, now, &renewing) {
            fleet.renewing();
            renew::report(keeper.renew(&committer).map(|_| shard_action.age.mark()));
        }
        if let Some(refreshed) = renew::refresh(&renewing, &view, cadence.refresh_due(now)) {
            cadence.refreshed(now);
            proactive.on_refresh(&refreshed, taking_clock.now_millis());
            fleet.refreshed(&renewing);
            posting.post(DeadSnapshot {
                live: refreshed.live,
                dead: refreshed.dead_with_epochs,
            });
        }
    })
    .map_err(|e| BootError::Cluster(format!("lease renewal thread: {e}")))?;
    let collecting = reaping::collecting(
        DeadLogParts {
            membership: Arc::clone(&membership),
            heads: Arc::clone(&heads),
            descriptors: Arc::clone(&descriptors),
            store: Arc::clone(&store),
            base: config.base.clone(),
            node_id: config.node_id.clone(),
            term: i64::try_from(first_epoch).unwrap_or(i64::MAX),
            budget: budget.clone(),
            buffer_bytes: READ_BUFFER,
            first_wait_millis: i64::try_from(node_config.janitor_every.as_millis())
                .unwrap_or(i64::MAX),
            predecessors: Some(Arc::clone(&predecessors)),
        },
        &clock,
        reaping::own_cover(config, role, predecessors, &ephemeral),
    );
    let dry_run = node_config.sweep.dry_run;
    let orphan_sweep = support::orphan_sweep(
        config,
        &store,
        &budget,
        Arc::clone(&clock),
        dry_run,
        buckets.clone(),
        Arc::clone(&live_members),
    );
    let tombstones = support::tombstone_pass(config, &store, &budget, Arc::clone(&clock));
    let dead_logs = Renewal::spawn_named("dead-log-pass", node_config.janitor_every, move || {
        if let Some(snapshot) = mailbox.take() {
            live_members.set(Arc::clone(&snapshot.live));
            let _ = collecting.run(&snapshot, dry_run);
            let _ = tombstones.run(&snapshot.live);
        }
    })
    .map_err(|e| BootError::Cluster(format!("dead log thread: {e}")))?;
    Ok(Node {
        edge,
        transport: Some(transport_server),
        provider_loop: provider::start(&membership, config, &advertise, &events, &joined.0)?,
        running: Some(running),
        renewal: Some(renewal),
        dead_logs: Some(dead_logs),
        orphan_sweep,
        loops,
        pack_collect: collect_packs(&node_config, config, &store, &membership, &clock, &budget),
        following: Some(following),
        hooks: Some((change_hook, plugin_state)),
        membership,
        farewell,
        node_id: config.node_id.clone(),
        ephemeral,
        crashed: false,
    })
}
