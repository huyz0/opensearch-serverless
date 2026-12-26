//! The serverless actions a member serving `ebs` answers other members on
//! its stock transport (spec `docs/specs/stock-ebs`, E3): the quorum write
//! log's replica, with its upkeep, copy confirmations and peer reads of its
//! local copies, each on lanes of their own and each request signed as
//! between serverless nodes with the bucket's transport secret. The member's
//! identity is its lease's: `node.name` and the stock ephemeral id, so a
//! writer that picked it from the leases addresses it. A Java node, or
//! anyone without the secret, is refused before any handler runs.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, SystemClock};
use oss_cluster::transport_secret::{CachedTransportSecrets, TransportSecretStore};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_transport::actions::blob::BLOB_READ_ACTION;
use oss_transport::actions::copy_confirm::COPY_CONFIRM_ACTION;
use oss_transport::actions::quorum_log::ACTIONS;
use oss_transport::auth::{AuthConfig, Authenticator};
use oss_transport::server::{Handlers, ServerConfig};
use oss_writer::log::NodeLogCommitter;

use crate::boot::NodeConfig;
use crate::boot::copy_confirm::lanes::copy_lanes;
use crate::boot::copy_confirm::quorum_log;
use crate::boot::renew::Renewal;
use crate::boot::transport::{Late, Slot};
use crate::handlers::Registry;
use crate::meta_registers::MetaRegisters;
use crate::quorum_replica::ReplicaSlot;

/// The workers of each serverless lane on a member: its transport memory is
/// shared with the shard actions and the manager's publications, so the
/// replica holds at most `(workers + queue)` runs of 16 MiB there.
const WORKERS: usize = 4;
/// Calls that may wait for a worker on each serverless lane of a member.
const QUEUE: usize = 8;
/// What the replica's answers (reads of a sealed epoch, up to 16 MiB each,
/// written twice) may hold, apart from the member's transport memory.
const ANSWER_BYTES: usize = 256 << 20;
/// What the peer reads' answers may hold, apart from the replica's.
const READ_BYTES: usize = 128 << 20;

/// The signed side of a member serving `ebs`: its quorum log replica,
/// whose actions check each request's signature, and the threads that
/// keep it.
pub(crate) struct Signed {
    /// The quorum log replica other members' writers append to.
    pub(crate) replica: Arc<ReplicaSlot>,
    /// What signs this member's own calls, and checks those it answers.
    pub(crate) auth: Arc<Authenticator>,
    /// Where the holder goes once its record is reconciled: until then a
    /// confirmation is refused as starting.
    pub(crate) confirm: Arc<Slot>,
    /// Where the peer reads of the local copies go once they are open.
    pub(crate) serve: Option<Arc<Slot>>,
    /// What the peer reads' answers reserve from: apart from the member's
    /// transport memory and from the replica's answers, so a burst of
    /// holders' copy reads cannot starve a takeover's reads of the log.
    pub(crate) reads: MemoryBudget,
    /// Forgets dead writers' epochs from the journal (the replica's
    /// upkeep), once the bucket's registers are known.
    upkeep: std::sync::OnceLock<Renewal>,
    /// Closes the replica when the member stops.
    _closer: Option<Renewal>,
}

impl Signed {
    /// Adds the replica's actions to `handlers` and their lane to `server`,
    /// for a member whose `config` runs the quorum log, with `store`'s
    /// transport secret and the stock `ephemeral` id; `None` for any other
    /// member, which adds nothing and reads nothing.
    ///
    /// # Errors
    ///
    /// An action already served, or a thread not started.
    pub(crate) fn add(
        (handlers, server): (&mut Handlers, &mut ServerConfig),
        config: &NodeConfig,
        (store, ephemeral): (&Arc<dyn BlobStore>, &str),
    ) -> Result<Option<Self>, String> {
        let Some(replica_lane) = quorum_log::lane(config) else {
            return Ok(None);
        };
        let ours = ACTIONS
            .iter()
            .chain(&[COPY_CONFIRM_ACTION, BLOB_READ_ACTION]);
        if let Some(served) = ours.into_iter().find(|a| handlers.contains_key(**a)) {
            return Err(format!("[{served}] is served twice"));
        }
        let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
        let secrets =
            TransportSecretStore::new(Arc::clone(store), &config.base, Arc::clone(&clock))
                .map_err(|e| format!("the transport secret: {e}"))?;
        let auth = Arc::new(Authenticator::new(
            AuthConfig {
                identity: oss_transport::auth::identity(&config.node_id, ephemeral),
                window_millis: crate::boot::limits::auth_window_millis(config.lease_ttl_millis),
                replay_capacity: config.replay_capacity,
            },
            Arc::new(CachedTransportSecrets::new(
                secrets,
                config.lease_ttl_millis,
            )),
            Arc::new(move || clock.now_millis()),
        ));
        let mut registry = Registry::new(Arc::clone(&auth));
        let late = |registry: &mut Registry, action: &str| {
            let late = Late::default();
            let slot = late.slot();
            registry
                .add(action, late)
                .map(|()| slot)
                .map_err(|e| e.to_string())
        };
        let confirm = late(&mut registry, COPY_CONFIRM_ACTION)?;
        let serve = match config.peer_reads {
            Some(_) => Some(late(&mut registry, BLOB_READ_ACTION)?),
            None => None,
        };
        let counts = Arc::new(oss_quorum_log::DiskCounts::default());
        let answers = answers_budget(ANSWER_BYTES)?;
        let replica = quorum_log::register(&mut registry, config, &answers, counts)
            .map_err(|e| e.to_string())?;
        // From here the journal's opener runs: the closer comes first, so
        // a later failure still lets the journal go.
        let closer = quorum_log::closer(&replica).map_err(|e| e.to_string())?;
        handlers.extend(registry.into_handlers());
        // The replica's, the confirmations' and the peer reads' lanes, as a
        // serverless node's, each held to the member's bounds.
        let lanes = std::iter::once(replica_lane).chain(copy_lanes(config));
        server.lanes.extend(lanes.map(|mut lane| {
            lane.workers = lane.workers.min(WORKERS);
            lane.queue = lane.queue.min(QUEUE);
            lane
        }));
        Ok(Some(Self {
            replica,
            auth,
            confirm,
            serve,
            reads: answers_budget(READ_BYTES)?,
            upkeep: std::sync::OnceLock::new(),
            _closer: closer,
        }))
    }

    /// Starts the replica's upkeep over the writers' log ensembles in
    /// `registers`, the bucket's, and of this member's own quorum log
    /// `committer`, when it writes one; once.
    ///
    /// # Errors
    ///
    /// The thread not started, or started already.
    pub(crate) fn keep(
        &self,
        config: &NodeConfig,
        (registers, store): (&MetaRegisters, &Arc<dyn BlobStore>),
        committer: Option<Arc<NodeLogCommitter>>,
    ) -> Result<(), String> {
        let state = registers.shard_state(store);
        let started = quorum_log::upkeep(&self.replica, (config, &state), committer)
            .map_err(|e| e.to_string())?;
        match started {
            Some(upkeep) => self
                .upkeep
                .set(upkeep)
                .map_err(|_| "the replica's upkeep runs already".to_owned()),
            None => Ok(()),
        }
    }
}

/// A budget of `bytes` the replica's or the peer reads' answers reserve
/// from: their own, so a burst of reads cannot take what the member's
/// publications need.
fn answers_budget(bytes: usize) -> Result<MemoryBudget, String> {
    let config = BudgetConfig::new(bytes)
        .with_pool(Pool::Transport, bytes)
        .map_err(|e| format!("the replica's memory: {e}"))?;
    Ok(MemoryBudget::new(&config))
}

#[cfg(test)]
#[path = "signed_tests.rs"]
mod tests;
