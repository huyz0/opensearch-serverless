//! Starts the commit push at boot: the push itself, the reader's answer to
//! it, and the held-shards exchange that tells a shard's new writer which
//! readers have it open.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use oss_cluster::lease::Membership;
use oss_transport::actions::held::HELD_ACTION;
use oss_transport::actions::push::PUSH_ACTION;
use oss_transport::server::Handler;

mod count_wiring;

use super::BootError;
use super::NodeConfig;
use super::renew::Renewal;
use super::support::Held;
use super::transport::Late;

/// How often a reader looks for a shard whose writer it has not told. A
/// pass that finds the writers and the open shards unchanged sends nothing
/// and looks up no owner.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(1);

/// The handler slots of the push and of the held-shards exchange, empty
/// until [`wire_commit_push`].
pub(super) struct Slots {
    push: Arc<OnceLock<Arc<dyn Handler>>>,
    held: Arc<OnceLock<Arc<dyn Handler>>>,
    pub(super) watch: Arc<OnceLock<Arc<dyn Handler>>>,
}

/// Registers the push and held-shards actions.
pub(super) fn register(registry: &mut crate::handlers::Registry) -> Result<Slots, BootError> {
    let mut slot = |action| {
        let late = Late::default();
        let slot = late.slot();
        registry
            .add(action, late)
            .map_err(|e| BootError::Cluster(e.to_string()))?;
        Ok::<_, BootError>(slot)
    };
    Ok(Slots {
        push: slot(PUSH_ACTION)?,
        held: slot(HELD_ACTION)?,
        watch: slot(oss_transport::actions::watch::WATCH_ACTION)?,
    })
}

/// Starts the commit push: this node's writer tells its own reader of each
/// commit it publishes, and the readers of the shard through the transport.
/// The reader answers pushes and, with the push on, tells each shard's new
/// writer that it has the shard open, on the thread returned.
pub(super) fn wire_commit_push(
    assembled: &crate::assemble::Assembled,
    (slots, threshold): (&Slots, &super::ism_loop::Slot),
    (client, auth): (
        &Arc<oss_transport::client::Client>,
        &Arc<oss_transport::auth::Authenticator>,
    ),
    membership: &Arc<Membership>,
    config: &NodeConfig,
    departed: &Arc<crate::departed::Departed>,
    partitions: Option<oss_blob::branch::live::Partitions>,
) -> Result<Option<Renewal>, BootError> {
    wire_copy_gates(&assembled.role, (client, auth), membership, config);
    count_wiring::wire(
        assembled,
        (&slots.watch, threshold),
        (client, auth),
        (membership, &config.node_id),
    )?;
    let push = crate::push::PushHandler::new(Arc::clone(&assembled.search));
    slots.push.set(Arc::new(push)).ok();
    use crate::push_link::{PlacementTargets, TransportPushLink};
    use crate::push_sender::PushSender;
    /// Readers a commit is pushed to besides the owner.
    const READERS: usize = 2;
    let targets = PlacementTargets::new(Held(Arc::clone(membership)), &config.node_id, READERS)
        .with_departed(Arc::clone(departed));
    let link = TransportPushLink::new(
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
    );
    let sink = crate::commit_push::CommitPush::start(
        PushSender::new(targets, link, true),
        Arc::clone(&assembled.search) as Arc<dyn crate::commit_push::LocalTake>,
        config.commit_push,
    )
    .map_err(|e| BootError::Cluster(format!("commit push thread: {e}")))?;
    let held = crate::held_handler::HeldHandler::new(
        Arc::clone(&assembled.role) as Arc<dyn crate::held_handler::NewestCommits>,
        sink.readers(),
        &config.node_id,
    );
    slots.held.set(Arc::new(held)).ok();
    assembled
        .role
        .set_commit_sink(Arc::clone(&sink) as Arc<dyn crate::writer::CommitSink>);
    let announcer = crate::held_announce::HeldAnnouncer::new(
        Held(Arc::clone(membership)),
        Arc::clone(&assembled.search),
        crate::held_announce::TransportHeldLink::new(Arc::clone(client), Arc::clone(auth)),
        &config.node_id,
    )
    .with_journals(partitions)
    .with_departed(Arc::clone(departed));
    if !config.commit_push {
        // With nothing pushed to other nodes, telling a writer is moot.
        return Ok(None);
    }
    let elsewhere = crate::held_elsewhere::ReadersToHolder::start(
        sink.readers(),
        Held(Arc::clone(membership)),
        crate::held_announce::TransportHeldLink::new(Arc::clone(client), Arc::clone(auth)),
        &config.node_id,
    )
    .map_err(|e| BootError::Cluster(format!("held-elsewhere thread: {e}")))?;
    sink.set_elsewhere(Arc::new(elsewhere));
    Renewal::spawn_named("held-readers", ANNOUNCE_EVERY, move || {
        announcer.pass(std::time::Instant::now());
    })
    .map(Some)
    .map_err(|e| BootError::Cluster(format!("held-readers thread: {e}")))
}

/// The confirm timeout before the register's first read: the default of
/// `serverless.copies.confirm_timeout_millis`.
const DEFAULT_DEADLINE_MILLIS: u64 = 10_000;

/// Installs the writer's copy gates: each publisher asks holders over the
/// transport before it swaps, while its shard's mode (its index's or the
/// cluster's) is on. A writer started with the cluster's mode off gets them
/// too, at mode off, so an index's own mode or a later cluster change takes
/// effect without a restart; a shard that is off publishes as before
/// (docs/specs/ebs-opt-in).
pub(crate) fn wire_copy_gates(
    role: &crate::writer::WriterRole,
    (client, auth): (
        &Arc<oss_transport::client::Client>,
        &Arc<oss_transport::auth::Authenticator>,
    ),
    membership: &Arc<Membership>,
    config: &NodeConfig,
) {
    use crate::copy_gate::{CopyGates, GateConfig, Mode, TransportConfirmLink};
    let gate = config.publish_after_copies;
    let gates = CopyGates::new(
        &config.node_id,
        &config.base,
        // ALLOC: once a node.
        Arc::new(Held(Arc::clone(membership))),
        Arc::new(TransportConfirmLink::new(
            Arc::clone(client),
            Arc::clone(auth),
        )),
        // Off until the register says otherwise: each read puts its mode,
        // copies, zones, timeout and the holders' pace in force.
        gate.map_or(
            GateConfig {
                mode: Mode::Off,
                rule: oss_cluster::copies::CopyRule::default(),
                deadline: Duration::from_millis(DEFAULT_DEADLINE_MILLIS),
                rate: crate::copy_tuning::DEFAULT_RECOVERY,
                spare: 0,
            },
            |gate| GateConfig {
                mode: if gate.enforce {
                    Mode::Enforce
                } else {
                    Mode::Observe
                },
                rule: gate.rule,
                deadline: Duration::from_millis(gate.deadline_millis),
                rate: crate::copy_tuning::DEFAULT_RECOVERY,
                spare: 0,
            },
        ),
    );
    if gate.is_some() && config.index_confirm_millis == 0 {
        oss_obs::warn!(
            "the publish gate is on with OSS_INDEX_CONFIRM_MS 0: no index cache, so every index is gated at serverless.copies.min, whatever its index.serverless.copies.min"
        );
    }
    if !role.set_copy_gates(gates) && gate.is_some() {
        oss_obs::warn!("OSS_EBS_PUBLISH_AFTER_COPIES is on but this node does not publish");
    }
}
