//! EBS mode's copy confirmations on the holder (docs/specs/ebs-copy-confirm):
//! behind `OSS_EBS_COPY_CONFIRM`, off by default. Off, the action answers
//! `Off` and runs nothing. On, it runs on a transport lane of its own, and
//! once the node holds its lease answers with a holder over the reader's
//! local copies and this node's holdings record, claimed for this process.

use std::sync::{Arc, OnceLock};

use oss_blob::BlobStore;
use std::time::Duration;

use oss_cluster::holdings::{Holdings, HoldingsError, Reconciled};
use oss_cluster::lease::{LeaseClock, Membership};
use oss_transport::actions::blob::BLOB_READ_ACTION;
use oss_transport::actions::copy_confirm::COPY_CONFIRM_ACTION;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::BootError;
use super::config::NodeConfig;
use crate::boot::transport::{Late, Slot};
use crate::copy_confirm::{ConfirmHandler, GroupRecord, Holder, HolderState};
use crate::lifecycle::Readiness;
use crate::local_copy::ConfirmLane;

pub(crate) mod ebs_drain;
mod ebs_repair;
mod ebs_shed;
pub(crate) mod gc_tick;
pub(crate) mod lanes;
pub(crate) mod peer_reads;
pub(crate) mod quorum_log;
pub(crate) mod quorum_writer;
pub(crate) mod released;
mod scrub;
mod state_role;

pub(super) use lanes::with_lane;

pub(super) use quorum_writer::WriterParts;
pub(super) use state_role::fresh_voter;

/// The lane, when the switch is on.
fn lane(config: &NodeConfig) -> Option<ConfirmLane> {
    config.local_copy.as_ref().and_then(|c| c.confirm)
}

/// The slots [`wire`] fills: the holder's confirmations, when the switch
/// is on, and the peer reads of the local copies, when the node keeps any.
pub(super) struct Slots {
    confirm: Option<Arc<Slot>>,
    serve: Option<Arc<Slot>>,
    quorum: Arc<crate::quorum_replica::ReplicaSlot>,
    state: Option<Arc<crate::state_role::GroupSet>>,
    /// The quorum log writer's parts, until [`wire`] installs it.
    writer: std::sync::Mutex<Option<WriterParts>>,
    /// The state admin a replica started before the node's parts were
    /// assembled made, for [`wire`] to hand them.
    early_admin: Arc<std::sync::OnceLock<Arc<crate::state_role::StateAdmin>>>,
}

impl Slots {
    /// With the quorum log writer [`wire`] installs, on a node that writes one.
    pub(super) fn with_writer(self, parts: Option<WriterParts>) -> Self {
        Self {
            writer: std::sync::Mutex::new(parts),
            ..self
        }
    }
}

/// Registers the actions: copy confirmations answering `Off` with the
/// switch off, else a slot [`wire`] fills; and, on a node that keeps local
/// copies, peer blob reads, a slot [`wire`] fills (a node without them does
/// not know the action, and an asker goes to S3).
pub(super) fn register(
    registry: &mut crate::handlers::Registry,
    config: &NodeConfig,
    budget: &oss_mem::MemoryBudget,
    cost: &crate::cost_stats::CostParts,
) -> Result<Slots, BootError> {
    let quorum = quorum_log::register(registry, config, budget, cost.replica_disk())?;
    let state = state_role::register(registry, config)?;
    let cluster = |e: crate::handlers::Duplicate| BootError::Cluster(e.to_string());
    let serve = match config.peer_reads {
        Some(_) => {
            let late = Late::default();
            let slot = late.slot();
            registry.add(BLOB_READ_ACTION, late).map_err(cluster)?;
            Some(slot)
        }
        None => None,
    };
    if lane(config).is_none() {
        registry
            .add(COPY_CONFIRM_ACTION, ConfirmHandler::new(None))
            .map_err(cluster)?;
        return Ok(Slots {
            confirm: None,
            serve,
            quorum,
            state,
            writer: std::sync::Mutex::default(),
            early_admin: Arc::default(),
        });
    }
    let late = Late::default();
    let slot = late.slot();
    registry.add(COPY_CONFIRM_ACTION, late).map_err(cluster)?;
    Ok(Slots {
        confirm: Some(slot),
        serve,
        quorum,
        state,
        writer: std::sync::Mutex::default(),
        early_admin: Arc::default(),
    })
}

/// What a holder asks of this node: whether it drains, and whether its
/// lease is self-valid by its own clock.
struct NodeState {
    membership: Arc<Membership>,
    readiness: Arc<Readiness>,
    clock: Arc<dyn LeaseClock>,
}

impl HolderState for NodeState {
    fn draining(&self) -> bool {
        self.readiness.state() == "draining"
    }

    fn self_valid(&self) -> bool {
        // Holds a lease, and it is still valid by this node's clock.
        self.membership.own_expires_at_millis() != 0
            && self.membership.self_valid_at(self.clock.now_millis())
    }
}

/// What [`wire`] reaches the node's state through: its membership,
/// readiness, clock, the transport client and signer, and the cluster
/// register as the node follows it.
type At<'a> = (
    &'a Arc<Membership>,
    &'a Arc<Readiness>,
    &'a Arc<dyn LeaseClock>,
    (
        &'a Arc<Client>,
        &'a Arc<Authenticator>,
        Arc<oss_types::settings::Live>,
    ),
);

/// Serves and asks peer reads of the local copies, when the node keeps
/// any; with the holder switch on, fills the confirm slot with a holder
/// over `search`'s local copies and this node's holdings record in
/// `store`, claimed for `ephemeral`, and starts the repair of lost holders
/// (docs/specs/ebs-repair).
///
/// # Errors
///
/// The record cannot be claimed, or a thread cannot start.
pub(super) fn wire(
    slots: &Slots,
    assembled: &crate::assemble::Assembled,
    (config, ephemeral, store): (&NodeConfig, &str, &Arc<dyn BlobStore>),
    (membership, readiness, clock, (client, auth, live)): At<'_>,
) -> Result<Vec<super::renew::Renewal>, BootError> {
    assembled.quorum_log.set(Arc::clone(&slots.quorum)).ok();
    let state = crate::cost_stats::state_of(assembled, store);
    let parts = slots
        .writer
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    let committer = match parts {
        Some(parts) => Some(quorum_writer::install(
            parts,
            &slots.quorum,
            (&assembled.role, &assembled.budget),
            config,
            (membership, clock),
            (client, auth, &live),
            (
                &state,
                #[cfg(all(feature = "reader", feature = "writer"))]
                Some(&assembled.quorum_force),
                #[cfg(not(all(feature = "reader", feature = "writer")))]
                None,
            ),
        )?),
        None => None,
    };
    let releasing = released::wire(&assembled.role, config, (&assembled.registers, store))?;
    // ALLOC: at most six guards, once a node. A Vec drops its items first
    // to last: the upkeep thread stops before the replica closer runs.
    let mut guards: Vec<_> = quorum_log::upkeep(&slots.quorum, (config, &state), committer)?
        .into_iter()
        .collect();
    guards.extend(quorum_log::closer(&slots.quorum)?);
    guards.extend(releasing);
    #[cfg(all(feature = "reader", feature = "writer"))]
    if let Some(admin) = slots.early_admin.get() {
        assembled.state_admin.set(Arc::clone(admin)).ok();
    }
    // Started early when the leases are on the group.
    if let Some(state) = slots.state.as_ref().filter(|_| !config.state_role.members) {
        guards.push(state_role::wire(
            state,
            config,
            (&crate::state_role::lease_view(membership), clock),
            (client, auth),
            (assembled.cost.get().map(AsRef::as_ref), &|admin| {
                #[cfg(all(feature = "reader", feature = "writer"))]
                assembled.state_admin.set(admin).ok();
                #[cfg(not(all(feature = "reader", feature = "writer")))]
                drop(admin);
            }),
        )?);
    }
    peer_reads::install(
        assembled,
        (config, slots.serve.as_ref()),
        (membership, clock),
        (client, auth, Arc::clone(&live)),
    );
    let Some(slot) = slots.confirm.as_ref() else {
        return Ok(guards);
    };
    let shared = (store, membership, clock);
    let repairing = ebs_repair::start(
        (config, &assembled.registers),
        shared,
        (client, auth, Arc::clone(&live)),
        (&assembled.repair, &state),
    )?;
    // The per-node GC, filled once the holder's record is reconciled.
    let gc: GcSlot = Arc::default();
    let collecting = gc_tick::start(&gc, &live, readiness)
        .map_err(|e| BootError::Cluster(format!("the ebs gc thread: {e}")))?;
    // The drain, filled with the GC: past the high mark, it sheds held
    // shards kept on node disks only after other holders keep them.
    let shed: ShedSlot = Arc::default();
    let shedding = match assembled.search.local_copies() {
        Some(copies) => Some(
            ebs_shed::start(&shed, copies, &live)
                .map_err(|e| BootError::Cluster(format!("the ebs shed thread: {e}")))?,
        ),
        None => None,
    };
    // Where the scrub copies a bad file from, before it can run.
    if let Some(copies) = assembled.search.local_copies() {
        let commits = ebs_drain::deleted_check(config, (&assembled.registers, store))
            .map_err(BootError::Cluster)?;
        scrub::install_sources(copies, commits, &config.node_id);
    }
    // The checksum scrub of what the holder pins, off at rate 0.
    let scrubbing = match (assembled.search.local_copies(), &config.local_copy) {
        (Some(copies), Some(local)) => Some(scrub::start(
            Arc::clone(copies),
            &local.dir,
            Arc::clone(&live),
        )?),
        _ => None,
    };
    let quorum = quorum_log::quorum_held(&slots.quorum, &state, (config, assembled));
    holder(
        slot,
        assembled,
        (config, ephemeral, store),
        (membership, readiness, clock, (client, auth, live)),
        (&gc, &shed, quorum),
    )?;
    guards.extend(repairing);
    guards.push(collecting);
    guards.extend(shedding);
    guards.extend(scrubbing);
    Ok(guards)
}

/// Where the per-node GC goes once the holder's record is reconciled.
type GcSlot = Arc<OnceLock<Arc<crate::node_gc::Watch>>>;

/// Where the drain goes once built, for the shed thread.
type ShedSlot = Arc<OnceLock<Arc<crate::ebs_drain::Evacuation>>>;

/// The holder [`wire`] fills `slot` with.
fn holder(
    slot: &Arc<Slot>,
    assembled: &crate::assemble::Assembled,
    (config, ephemeral, store): (&NodeConfig, &str, &Arc<dyn BlobStore>),
    (membership, readiness, clock, (client, auth, live)): At<'_>,
    (gc, shed, quorum): (
        &GcSlot,
        &ShedSlot,
        Option<Arc<dyn crate::ebs_drain::QuorumHeld>>,
    ),
) -> Result<(), BootError> {
    let Some(copies) = assembled.search.local_copies() else {
        // The holder switch is the cluster's: a node that keeps no copies
        // (it serves no reads) holds nothing and answers `Off`.
        oss_obs::warn!(
            "serverless.copies.holder.enabled is on, but this node keeps no local copies: it confirms nothing, and publishes no shard of an index on node disks"
        );
        slot.set(Arc::new(ConfirmHandler::new(None))).ok();
        return Ok(());
    };
    // One owner register write a process start.
    let holdings = Holdings::claim(
        crate::cost_stats::state_of(assembled, store),
        &config.base,
        &config.node_id,
        ephemeral,
    )
    .map_err(|e| BootError::Cluster(format!("the holdings record: {e}")))?;
    let state = NodeState {
        membership: Arc::clone(membership),
        readiness: Arc::clone(readiness),
        clock: Arc::clone(clock),
    };
    // What the node's drain reads of this holder's confirmations.
    let activity: Arc<crate::copy_confirm::Activity> = Arc::default();
    let (answered, fetched) = (Arc::clone(&activity), Arc::clone(copies));
    let draw = move || {
        let answers = answered.answers();
        answers.any().then(|| answers.json(fetched.holder_copies()))
    };
    assembled.holder.set(Box::new(draw)).ok();
    let parts = ebs_drain::parts(
        config,
        (&assembled.registers, store),
        membership,
        (client, auth),
    )
    .map_err(BootError::Cluster)?;
    let deleted = ebs_drain::deleted_check(config, (&assembled.registers, store))
        .map_err(BootError::Cluster)?;
    let collect = (
        (assembled.registers.stripes(Arc::clone(store), &config.base))
            .map_err(|e| BootError::Cluster(format!("the gc's change stripes: {e}")))?,
        ebs_drain::deleted_check(config, (&assembled.registers, store))
            .map_err(BootError::Cluster)?,
        Arc::clone(gc),
        Arc::clone(&assembled.gc),
    );
    // A drain asked before the record is reconciled answers `starting`,
    // and starts once the evacuation is built.
    let drain = ebs_drain::NodeDrain::new();
    if !readiness.set_evacuation(Arc::clone(&drain) as Arc<dyn crate::lifecycle::Evacuate>) {
        return Err(BootError::Cluster(
            "the node's drain was set twice".to_owned(),
        ));
    }
    let (slot, copies, shed) = (Arc::clone(slot), Arc::clone(copies), Arc::clone(shed));
    let own_gates = assembled.role.copy_gates();
    // A drain keeps the sets of the shards this node still writes.
    let role = Arc::clone(&assembled.role);
    // ALLOC: once a node.
    let writes: crate::ebs_drain::Writes =
        Box::new(move |uuid, number| role.writes_now(uuid, number));
    // The repair copies up again what the start dropped of indices on node
    // disks (started before the holder); the lines wait on the node's disk,
    // written before the record drops them.
    let repair = assembled.repair.get().cloned();
    let relost = relost_file(config);
    // Off the boot path: the record is reconciled, then the holder answers;
    // until then the action is refused as starting, and the node renews its
    // lease meanwhile.
    std::thread::Builder::new()
        .name("holdings-reconcile".to_owned())
        .spawn(move || {
            let Some(holdings) = reconciled(
                holdings,
                &copies
                    .held_shards()
                    .into_iter()
                    .map(|(shard, index)| oss_format::holding_line(&shard, index.as_deref()))
                    // ALLOC: one record line a held shard, once at start.
                    .collect::<Vec<_>>(),
                &mut |lines| relost.as_ref().is_some_and(|file| file.keep(lines)),
            ) else {
                drain.not_owner();
                return;
            };
            if let Some(file) = relost {
                let waiting = file.lines().len();
                if waiting > 0 {
                    oss_obs::info!(
                        "holdings record: shards recorded and not held any more wait to be copied up",
                        shards = waiting
                    );
                }
                if let Some(repair) = &repair {
                    repair.relost(Arc::new(file));
                }
            }
            let holdings = Arc::new(holdings);
            let holder = Holder::new(
                Arc::clone(&copies) as Arc<dyn crate::copy_confirm::CopyFiles>,
                Arc::new(GroupRecord::new(Arc::clone(&holdings))),
                Arc::new(state),
                Arc::clone(&activity),
            );
            let holder = Arc::new(holder);
            // Before the holder answers or keeps the writer's own copies: a
            // confirmation answered from here on keeps its shard through the
            // deleted-index pass below.
            let looked = std::time::Instant::now();
            // The writer keeps its own copies of indices on node disks
            // through its holder: until now, their shards are not ready.
            if let Some(gates) = &own_gates {
                gates.set_on_disks_store(Arc::new(copies.local_only()));
                gates.set_own_keep(Arc::clone(&holder) as Arc<dyn crate::copy_gate::OwnKeep>);
            }
            slot.set(Arc::new(ConfirmHandler::new(Some(holder)))).ok();
            let (stripes, looks, gc, stats) = collect;
            let watch = Arc::new(crate::node_gc::Watch::new(
                Box::new(stripes),
                Box::new(looks),
                Arc::clone(&copies) as Arc<dyn crate::node_gc::Held>,
                Arc::clone(&holdings) as Arc<dyn crate::node_gc::Record>,
            ));
            // The marks first: a delete after the start's look-up began is
            // seen at the first pass.
            watch.mark();
            ebs_drain::release_deleted(&deleted, &copies, &holdings, looked);
            let drawn = Arc::clone(&watch);
            stats.set(Box::new(move || drawn.stats().json())).ok();
            gc.set(watch).ok();
            let built = ebs_drain::install(
                &drain,
                parts,
                (copies, activity, holdings),
                live,
                (writes, quorum),
            );
            shed.set(built).ok();
        })
        .map_err(|e| BootError::Cluster(format!("the holdings reconcile thread: {e}")))?;
    Ok(())
}

/// How long the reconcile waits before trying again, at first and at most.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(60);

/// `holdings` once its record names exactly `held` (record lines of the
/// shards the replayed pins hold, each with its index's name when known): one read a chunk its summary marks, a write a chunk changed or inherited from
/// the previous process; the lines it drops are added to `dropped`. A failure is tried again, backing off, since
/// chunks already read are not read again; `None` once another process
/// owns the record, when this one never confirms.
pub(crate) fn reconciled(
    mut holdings: Holdings,
    held: &[String],
    keep: &mut dyn FnMut(&[String]) -> bool,
) -> Option<Holdings> {
    // ALLOC: one borrowed name a held shard, once at start.
    let names: Vec<&str> = held.iter().map(String::as_str).collect();
    let mut wait = RETRY_FIRST;
    loop {
        match holdings.reconcile_dropping(&names, keep) {
            Ok(done) => {
                if done != Reconciled::default() {
                    oss_obs::info!("holdings record reconciled", done = &format!("{done:?}"));
                }
                return Some(holdings);
            }
            Err(HoldingsError::Fenced) => {
                oss_obs::warn!(
                    "holdings record: another process owns it; this one confirms nothing"
                );
                return None;
            }
            Err(e) => {
                oss_obs::warn!(
                    "holdings record: reconcile failed, trying again",
                    wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                    why = &e.to_string()
                );
                std::thread::sleep(wait);
                wait = wait.saturating_mul(2).min(RETRY_MOST);
            }
        }
    }
}

/// The lines a start dropped, waiting beside the node's local copies;
/// `None` (the record then keeps every chunk with such a line) when there
/// is no local copy directory or the file cannot be read.
fn relost_file(config: &NodeConfig) -> Option<crate::ebs_repair::RelostFile> {
    let dir = &config.local_copy.as_ref()?.dir;
    crate::ebs_repair::RelostFile::open(dir)
        .map_err(|e| {
            oss_obs::warn!(
                "relost lines: not read, the record keeps what it names",
                why = &e.to_string()
            );
        })
        .ok()
}
