//! The quorum write log's writer side at boot (docs/specs/ebs-quorum-writer):
//! with `serverless.wal.node_log.quorum.enabled` and the replica both on,
//! a second committer for the shards of `ebs` indices, its own copy on
//! this node's replica and its peers the live leases advertising one,
//! called over signed transport calls. With either off nothing is built:
//! no register read, no peer call, no thread.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::StateStore;
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_quorum_log::QuorumReplica;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_writer::log::quorum::{LogPeer, OwnCopy, QuorumLog};
use oss_writer::log::{CommitterConfig, NodeLogCommitter, NodeLogStore};
use oss_writer::takeover::Predecessors;

use crate::boot::BootError;
use crate::boot::config::NodeConfig;
use crate::quorum_peer::{
    Fresh, LeaseClock as PeerClock, LeasePeers, QuorumReaders, SealTimeoutNow, TransportLogPeer,
};
use crate::quorum_replica::ReplicaSlot;
use crate::writer::{HeadAdmission, ShardNames};

/// How long one call to a peer's replica may take: a worker waits on it,
/// and the peer gets no other run until it returns.
const PEER_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// What the quorum committer shares with the S3 one, taken where the S3
/// one is built: the node's log names, the shard admission over heads,
/// and how windows form.
pub(in crate::boot) struct WriterParts {
    log: NodeLogStore,
    admission: HeadAdmission,
    config: CommitterConfig,
    /// The takeover's predecessors, given the quorum reader.
    predecessors: Option<Arc<Predecessors>>,
}

impl WriterParts {
    /// The parts, on a node whose configuration writes the quorum log.
    pub(in crate::boot) fn of(
        config: &NodeConfig,
        log: &NodeLogStore,
        (heads, names, ephemeral): (&Arc<ShardHeadStore>, &Arc<ShardNames>, &str),
    ) -> Option<Self> {
        if !config.quorum_log.is_some_and(|q| q.writes) || config.local_copy.is_none() {
            return None;
        }
        Some(Self {
            log: log.clone(),
            admission: HeadAdmission::new(
                Arc::clone(heads),
                Arc::clone(names),
                &config.node_id,
                ephemeral,
            ),
            config: crate::boot::config::write_limit::log_window::committer(config),
            predecessors: None,
        })
    }

    /// These parts, giving the takeover's `predecessors` a quorum reader.
    pub(in crate::boot) fn reading(mut self, predecessors: Arc<Predecessors>) -> Self {
        self.predecessors = Some(predecessors);
        self
    }
}

/// Where the closer of a gone node's epochs goes, on a node with the route.
#[cfg(all(feature = "reader", feature = "writer"))]
pub(super) type ForceSlot = crate::quorum_peer::force::ForceSlot;
/// No route on a node without both roles.
#[cfg(not(all(feature = "reader", feature = "writer")))]
pub(super) type ForceSlot = ();

/// The node's replica, once its slot opened.
struct Own(Arc<ReplicaSlot>);

impl OwnCopy for Own {
    fn replica(&self) -> Option<Arc<QuorumReplica>> {
        self.0.replica()
    }
}

/// Gives `role` its quorum log committer, from `parts`; the committer,
/// for the node's upkeep thread.
pub(super) fn install(
    parts: WriterParts,
    slot: &Arc<ReplicaSlot>,
    (role, budget): (&crate::writer::WriterRole, &oss_mem::MemoryBudget),
    config: &NodeConfig,
    (membership, clock): (&Arc<Membership>, &Arc<dyn LeaseClock>),
    (client, auth, live): (
        &Arc<Client>,
        &Arc<Authenticator>,
        &Arc<oss_types::settings::Live>,
    ),
    (state, force): (&Arc<dyn StateStore>, Option<&ForceSlot>),
) -> Result<Arc<NodeLogCommitter>, BootError> {
    let millis: PeerClock = {
        let clock = Arc::clone(clock);
        Arc::new(move || clock.now_millis())
    };
    let leases: Arc<dyn crate::push_link::Leases> = Arc::clone(membership) as _;
    let fresh = Arc::new(Fresh::default());
    let lease_of = LeasePeers::process_of_fresh(
        Arc::clone(&leases),
        Arc::clone(&millis),
        {
            let membership = Arc::clone(membership);
            Box::new(move || membership.request_refresh())
        },
        Arc::clone(&fresh),
    );
    // A call refused by a restarted peer's new process reads that node's
    // lease once, so the next call names the new process.
    let stale: Box<crate::quorum_peer::StaleView> = {
        let membership = Arc::clone(membership);
        Box::new(move |node: &str| {
            if let Ok(Some(lease)) = membership.read(node) {
                fresh.put(lease);
            }
        })
    };
    let link: Arc<dyn LogPeer> = Arc::new(
        TransportLogPeer::new(
            Arc::clone(client),
            Arc::clone(auth),
            lease_of,
            PEER_CALL_TIMEOUT,
            budget.clone(),
        )
        .on_stale_view(stale),
    );
    let state = Arc::clone(state);
    let log = QuorumLog::new(
        &config.node_id,
        &config.base,
        Arc::clone(&state),
        Box::new(LeasePeers::new(
            &config.node_id,
            leases,
            Arc::clone(&millis),
        )),
        Arc::clone(&link),
        Box::new(Own(Arc::clone(slot))),
        crate::quorum_log_setting::writer_config(&*live.current()),
    );
    let committer = Arc::new(NodeLogCommitter::quorum(
        parts.log,
        log,
        Box::new(parts.admission),
        parts.config,
    ));
    if let Some(predecessors) = &parts.predecessors {
        let live = Arc::clone(live);
        let timeout: SealTimeoutNow = Arc::new(move || {
            crate::quorum_log_setting::writer_config(&*live.current()).seal_timeout
        });
        #[cfg(all(feature = "reader", feature = "writer"))]
        if let Some(slot) = force {
            let live_now = Arc::clone(&timeout);
            let leases = Arc::clone(membership);
            let clock = Arc::clone(&millis);
            let closer = crate::quorum_peer::force::QuorumForce::new(
                (Arc::clone(&state), &config.base),
                Arc::clone(&link),
                Box::new(move || live_now()),
                Box::new(move |node: &str| {
                    // A lease read that fails counts as live: nothing closes.
                    leases
                        .read(node)
                        .map_or(true, |l| l.is_some_and(|l| l.expires_at_millis > clock()))
                }),
            );
            slot.set(Arc::new(closer)).ok();
        }
        let readers = QuorumReaders::new(
            (&config.node_id, &config.base),
            state,
            link,
            Arc::clone(&committer),
            timeout,
        );
        if !predecessors.install_quorum(readers.factory()) {
            return Err(BootError::Cluster(
                "the takeover reads quorum logs already".to_owned(),
            ));
        }
    }
    if role.with_quorum_log(Arc::clone(&committer)) {
        Ok(committer)
    } else {
        Err(BootError::Cluster(
            "the writer has a quorum log committer already".to_owned(),
        ))
    }
}
