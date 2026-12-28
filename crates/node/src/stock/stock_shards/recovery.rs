//! A replica copy's peer recovery from its primary, as
//! `PeerRecoveryTargetService` runs it at 3.10.0: the copy asks the node
//! holding the active primary to start (`start_recovery`), naming its last
//! commit's files and the sequence number it needs operations from; the
//! primary then drives the copy through the target actions
//! ([`super::target_actions`]) and answers the start request once the copy
//! is finalized.
//!
//! The start request waits for the whole recovery, so it runs on a thread
//! of its own: [`Engine::prepare`](super::super::data_plane::Engine::prepare)
//! answers pending while it runs, and the data plane opens the copy, and
//! reports it started, once it has finished. A primary that is not ready
//! (the copy's shard not yet active there, a recovery of the same copy
//! still being cancelled) is asked again after
//! `indices.recovery.retry_delay_state_sync`'s default, a lost connection
//! after `retry_delay_network`'s, each time with a new recovery over the
//! copy's directory, for at most `recovery_activity_timeout`'s default;
//! any other failure fails the copy with its reason. A copy no longer
//! assigned here stops its recovery and is let go.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_wire::recovery::actions::START_RECOVERY;
use oss_stock_wire::recovery::{RecoveryResponse, StartRecoveryRequest};
use oss_stock_wire::shard::ShardId;
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::exception_fields::{CONNECT_TRANSPORT, SHARD_STATE};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

use super::super::committed::Committed;
use super::shards::{lock, mapping_in};
use super::slot::Slot;

/// `indices.recovery.retry_delay_state_sync`'s default: the wait before a
/// recovery the primary was not ready for is asked again.
const RETRY_STATE: Duration = Duration::from_millis(500);
/// `indices.recovery.retry_delay_network`'s default: the wait after a
/// lost connection.
const RETRY_NETWORK: Duration = Duration::from_secs(5);
/// `indices.recovery.recovery_activity_timeout`'s default: how long a
/// recovery is asked again before it fails.
const ACTIVITY: Duration = Duration::from_secs(30 * 60);
/// How long the start request may run: as long as a recovery's files take
/// to copy, so only a stop or a copy unassigned cuts it.
const START_DEADLINE: Duration = Duration::from_secs(24 * 60 * 60);
/// The largest start request written: a shard id, two nodes and the
/// target's commit's file list.
const MAX_START: usize = 16 << 20;
/// How often a wait between attempts looks for a stop.
const TICK: Duration = Duration::from_millis(100);

/// `CancellableThreads.ExecutionCancelledException`'s registry id.
const CANCELLED: i32 = 2;
/// `IndexNotFoundException`'s.
const INDEX_NOT_FOUND: i32 = 16;
/// `ShardNotFoundException`'s.
const SHARD_NOT_FOUND: i32 = 11;
/// `RecoveryEngineException`'s, which wraps a recovery step's failure.
const RECOVERY_ENGINE: i32 = 76;
/// `DelayRecoveryException`'s.
const DELAY_RECOVERY: i32 = 92;
/// `CircuitBreakingException`'s.
const CIRCUIT_BREAKING: i32 = 133;

/// Where a copy's recovery is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Running.
    Running,
    /// Finished: the copy is open.
    Done,
    /// Failed, for the reason named.
    Failed(String),
}

/// A recovery's state on its copy's slot.
#[derive(Debug)]
pub(crate) struct Job {
    /// The id of the recovery attempt running, which the primary's
    /// requests name.
    pub(crate) recovery_id: i64,
    /// The request numbers of the attempt already applied: a request sent
    /// again after a fault is answered without being applied twice.
    pub(crate) seen: HashSet<i64>,
    /// Where it is.
    pub(crate) outcome: Outcome,
}

/// Sends the start request to the primary's node and waits for its answer.
pub(crate) trait StartCall: Send + Sync {
    /// Sends `request` to `to`, answering once the recovery finished.
    ///
    /// # Errors
    ///
    /// The call failing, or the primary failing the recovery.
    fn start(
        &self,
        to: &DiscoveryNode,
        request: &StartRecoveryRequest,
        give_up: &dyn Fn() -> bool,
    ) -> Result<(), CallError>;
}

/// The start request over the member's transport client.
pub(crate) struct OverClient(pub(crate) Arc<Client>);

impl StartCall for OverClient {
    fn start(
        &self,
        to: &DiscoveryNode,
        request: &StartRecoveryRequest,
        give_up: &dyn Fn() -> bool,
    ) -> Result<(), CallError> {
        let port = u16::try_from(to.address.port).map_err(|_| CallError::Unreached)?;
        let peer = PeerId {
            address: std::net::SocketAddr::new(to.address.ip, port),
            // ALLOC: one ephemeral id a recovery attempt.
            ephemeral_id: Some(to.ephemeral_id.clone()),
            zone: None,
        };
        let now = Instant::now();
        let call = Call {
            action: START_RECOVERY,
            headers: &[],
            compress: false,
            deadline: now.checked_add(START_DEADLINE).unwrap_or(now),
        };
        // ALLOC: the request, bounded by its commit's file list.
        let mut body = Vec::new();
        request
            .write(&mut Output::new(&mut body, MAX_START))
            .map_err(|_| CallError::TooLarge)?;
        let answer = self
            .0
            .call_until(&peer, call, give_up, |out| out.bytes(&body))?;
        let mut input = Input::new(answer.message());
        RecoveryResponse::read(&mut input).map_err(|e| {
            CallError::Remote(RemoteException {
                kind: Some(ExceptionKind::Jdk(14)),
                // ALLOC: one message a malformed answer.
                message: Some(format!("the start recovery answer did not read: {e}")),
                complete: true,
                ..RemoteException::default()
            })
        })?;
        Ok(())
    }
}

/// What the recoveries of this member share.
pub(crate) struct Recoveries {
    /// The applied state, to find the primary and see the copy still
    /// assigned.
    pub(crate) committed: Arc<Committed>,
    /// This member's node id.
    pub(crate) local: String,
    /// The start request.
    pub(crate) caller: Arc<dyn StartCall>,
    /// The next recovery id.
    next_id: AtomicI64,
}

/// What to do after a failed attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum After {
    /// Ask again after the wait.
    Retry(Duration),
    /// Fail the copy for the reason named.
    Fail(String),
}

/// `RecoveryResponseHandler.onException`: whether a failed start request
/// is asked again, and after how long.
pub(crate) fn after(error: &CallError) -> After {
    match error {
        CallError::Refused
        | CallError::Unreached
        | CallError::Io(_)
        | CallError::Busy
        | CallError::Timeout => After::Retry(RETRY_NETWORK),
        CallError::Remote(e) | CallError::Unauthorized(e) => remote(e),
        // ALLOC: one reason a failed recovery.
        other => After::Fail(format!("the recovery's start request failed: {other:?}")),
    }
}

fn remote(e: &RemoteException) -> After {
    let mut cause = e.root();
    // A failed recovery step wraps its cause, sometimes twice.
    for _ in 0..2 {
        if cause.kind == Some(ExceptionKind::OpenSearch(RECOVERY_ENGINE))
            && let Some(inner) = cause.cause.as_deref()
        {
            cause = inner.root();
        }
    }
    let message = cause.message.as_deref().unwrap_or("");
    match cause.kind {
        Some(ExceptionKind::OpenSearch(CANCELLED)) => {
            // ALLOC: one reason a failed recovery.
            After::Fail(format!("source has canceled the recovery: {message}"))
        }
        Some(ExceptionKind::OpenSearch(id))
            if SHARD_STATE.contains(&id)
                || id == INDEX_NOT_FOUND
                || id == SHARD_NOT_FOUND
                || id == DELAY_RECOVERY =>
        {
            After::Retry(RETRY_STATE)
        }
        Some(ExceptionKind::OpenSearch(id))
            if CONNECT_TRANSPORT.contains(&id) || id == CIRCUIT_BREAKING =>
        {
            After::Retry(RETRY_NETWORK)
        }
        // ALLOC: one reason a failed recovery.
        _ => After::Fail(format!("the primary failed the recovery: {message}")),
    }
}

/// The copy a recovery is for.
#[derive(Debug, Clone)]
pub(crate) struct Recovering {
    /// The shard.
    pub(crate) shard: ShardId,
    /// The copy's allocation id.
    pub(crate) allocation_id: String,
    /// The shard's primary term.
    pub(crate) primary_term: i64,
}

impl Recoveries {
    /// Recoveries of `local`'s copies, asking through `caller`.
    pub(crate) fn new(
        committed: Arc<Committed>,
        local: String,
        caller: Arc<dyn StartCall>,
    ) -> Self {
        Self {
            committed,
            local,
            caller,
            next_id: AtomicI64::new(1),
        }
    }

    /// Whether `state` still assigns `copy` here, initializing.
    pub(crate) fn assigned(&self, state: &ClusterState, copy: &Recovering) -> bool {
        state
            .routing_table
            .indices
            .get(&copy.shard.index.name)
            .filter(|t| t.index.uuid == copy.shard.index.uuid)
            .and_then(|t| t.shards.get(&copy.shard.id))
            .is_some_and(|table| {
                table.shards.iter().any(|c| {
                    c.state == state::INITIALIZING
                        && c.current_node_id.as_deref() == Some(self.local.as_str())
                        && c.allocation_id.as_ref().map(|a| a.id.as_str())
                            == Some(copy.allocation_id.as_str())
                })
            })
    }

    fn still_assigned(&self, copy: &Recovering) -> bool {
        !self.committed.is_closed()
            && self
                .committed
                .get()
                .is_some_and(|state| self.assigned(&state, copy))
    }

    /// The node holding the shard's active primary, and this one, as
    /// `state` names them.
    fn nodes(
        &self,
        state: &ClusterState,
        shard: &ShardId,
    ) -> Option<(DiscoveryNode, DiscoveryNode)> {
        let table = state
            .routing_table
            .indices
            .get(&shard.index.name)?
            .shards
            .get(&shard.id)?;
        let primary = table
            .shards
            .iter()
            .find(|c| c.primary && (c.state == state::STARTED || c.state == state::RELOCATING))?;
        let nodes = &state.nodes.nodes;
        let source = nodes.get(primary.current_node_id.as_deref()?)?.clone();
        let target = nodes.get(&self.local)?.clone();
        Some((source, target))
    }

    /// Starts `copy`'s recovery into `slot` on a thread of its own.
    ///
    /// # Errors
    ///
    /// The thread not starting.
    pub(crate) fn spawn(
        self: &Arc<Self>,
        copy: Recovering,
        slot: Arc<Mutex<Slot>>,
    ) -> std::io::Result<()> {
        let recoveries = Arc::clone(self);
        thread::Builder::new()
            .name("stock-recovery".into())
            .spawn(move || {
                let outcome = recoveries.run(&copy, &slot);
                let mut held = lock(&slot);
                if let Some(job) = held.job.as_mut() {
                    job.outcome = outcome;
                }
            })
            .map(|_| ())
    }

    /// Runs attempts until one finishes, fails, or the copy is let go.
    fn run(&self, copy: &Recovering, slot: &Mutex<Slot>) -> Outcome {
        let give_up_by = Instant::now().checked_add(ACTIVITY);
        loop {
            if !self.still_assigned(copy) {
                drop(lock(slot).shut(false));
                return Outcome::Failed("the copy is no longer assigned here".to_owned());
            }
            let after = match self.attempt(copy, slot) {
                Ok(()) => return Outcome::Done,
                Err(after) => after,
            };
            let wait = match after {
                After::Fail(why) => {
                    drop(lock(slot).shut(false));
                    oss_obs::warn!(
                        "a stock replica's recovery failed",
                        index = copy.shard.index.name.as_str(),
                        shard = copy.shard.id,
                        why = why.as_str()
                    );
                    return Outcome::Failed(why);
                }
                After::Retry(wait) => wait,
            };
            if give_up_by.is_some_and(|by| Instant::now() > by) {
                drop(lock(slot).shut(false));
                return Outcome::Failed(format!(
                    "no recovery started within {} minutes",
                    ACTIVITY.as_secs() / 60
                ));
            }
            let until = Instant::now()
                .checked_add(wait)
                .unwrap_or_else(Instant::now);
            while Instant::now() < until && !self.committed.is_closed() {
                thread::sleep(TICK);
            }
        }
    }

    /// One attempt: a new recovery over the directory, asked of the
    /// primary.
    fn attempt(&self, copy: &Recovering, slot: &Mutex<Slot>) -> Result<(), After> {
        let state = self.committed.get().ok_or(After::Retry(RETRY_STATE))?;
        let Some((source, target)) = self.nodes(&state, &copy.shard) else {
            return Err(After::Retry(RETRY_STATE));
        };
        let mapping = mapping_in(&state, &copy.shard.index.name, &copy.shard.index.uuid)
            .map_err(After::Fail)?;
        let recovery_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let start = {
            let mut held = lock(slot);
            let start = held
                .begin_recovery(mapping, (copy.primary_term, recovery_id), true)
                .map_err(After::Fail)?;
            held.job = Some(Job {
                recovery_id,
                seen: HashSet::new(),
                outcome: Outcome::Running,
            });
            start
        };
        let request = StartRecoveryRequest {
            parent: TaskId::EMPTY,
            recovery_id,
            shard: copy.shard.clone(),
            // ALLOC: the request's fields, once an attempt.
            target_allocation_id: copy.allocation_id.clone(),
            source_node: source.clone(),
            target_node: target,
            metadata: start.metadata,
            primary_relocation: false,
            starting_seq_no: start.starting_seq_no,
        };
        let give_up = || !self.still_assigned(copy);
        self.caller
            .start(&source, &request, &give_up)
            .map_err(|e| after(&e))?;
        lock(slot).finish_recovery().map_err(After::Fail)
    }
}
