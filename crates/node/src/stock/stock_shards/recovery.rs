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
//! copy's directory, for as long as the copy is assigned here. An attempt
//! the primary sends nothing for during `recovery_activity_timeout`'s
//! default fails. A cancel by the source lets the copy go without a
//! failure report, and the data plane starts it again; any other failure
//! fails the copy with its reason. A copy no longer assigned here stops
//! its recovery and is let go.

use std::collections::BTreeMap;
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
/// `indices.recovery.recovery_activity_timeout`'s default: how long an
/// attempt may go with no request from the primary before it fails.
const ACTIVITY: Duration = Duration::from_secs(30 * 60);
/// How long the start request may run at most: as long as a recovery's
/// files take to copy, so in practice an inactive attempt, a stop or a
/// copy unassigned cuts it first.
const START_DEADLINE: Duration = Duration::from_secs(24 * 60 * 60);
/// The stream's key for `IllegalStateException`.
const ILLEGAL_STATE: i32 = 14;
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

/// Where a copy's recovery is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Running.
    Running,
    /// Finished: the copy is open.
    Done,
    /// Given up without a failure report, as Java gives up a recovery its
    /// source cancelled: the copy is let go and started again.
    Dropped,
    /// Failed, for the reason named.
    Failed(String),
}

/// A recovery's state on its copy's slot.
#[derive(Debug)]
pub(crate) struct Job {
    /// The id of the recovery attempt running, which the primary's
    /// requests name.
    pub(crate) recovery_id: i64,
    /// Every request number of the attempt up to this one has been
    /// answered (`RecoveryRequestTracker`'s checkpoint).
    pub(crate) answered_to: i64,
    /// The answers of the requests above it: a request sent again after a
    /// fault gets its first answer, and is not applied twice. A failed one
    /// stays; the attempt fails with it.
    pub(crate) answers: BTreeMap<i64, Result<Option<i64>, RemoteException>>,
    /// When the primary last sent a request of the attempt, or it started.
    pub(crate) active_at: Instant,
    /// Where it is.
    pub(crate) outcome: Outcome,
}

impl Job {
    /// A job for attempt `recovery_id`, active now.
    pub(crate) fn new(recovery_id: i64) -> Self {
        Self {
            recovery_id,
            answered_to: -1,
            answers: BTreeMap::new(),
            active_at: Instant::now(),
            outcome: Outcome::Running,
        }
    }

    /// The answer already given to request `seq_no`, if any: a request at
    /// or below the checkpoint was answered and let go, so it is applied.
    pub(crate) fn answered(&self, seq_no: i64) -> Option<Result<Option<i64>, RemoteException>> {
        if seq_no <= self.answered_to {
            return Some(Ok(None));
        }
        self.answers.get(&seq_no).cloned()
    }

    /// Keeps `answer` for request `seq_no` and moves the checkpoint past
    /// every request answered in order, dropping their answers.
    pub(crate) fn answer(&mut self, seq_no: i64, answer: Result<Option<i64>, RemoteException>) {
        // ALLOC: one answer a request past the checkpoint; the source sends
        // a bounded number at once, and the checkpoint takes them back.
        self.answers.insert(seq_no, answer);
        loop {
            let next = self.answered_to.saturating_add(1);
            match self.answers.get(&next) {
                Some(Ok(_)) => {
                    self.answers.remove(&next);
                    self.answered_to = next;
                }
                _ => break,
            }
        }
    }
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
                kind: Some(ExceptionKind::Jdk(ILLEGAL_STATE)),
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
    /// A primary's calls to its copies and the manager.
    pub(crate) peers: Arc<dyn super::peers::PeerCall>,
    /// The next recovery id.
    next_id: AtomicI64,
    /// What names this process's recoveries' temporary files apart from an
    /// earlier process's, whose ids started from one too.
    nonce: u64,
}

/// What to do after a failed attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum After {
    /// Ask again after the wait.
    Retry(Duration),
    /// Let the copy go with no failure report.
    Drop(String),
    /// Fail the copy for the reason named.
    Fail(String),
}

/// `RecoveryResponseHandler.onException`: whether a failed start request
/// is asked again, and after how long.
pub(crate) fn after(error: &CallError) -> After {
    match error {
        // A lost or refused connection; this client's own sockets busy.
        CallError::Refused | CallError::Unreached | CallError::Io(_) | CallError::Busy => {
            After::Retry(RETRY_NETWORK)
        }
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
            // ALLOC: one reason a dropped recovery.
            After::Drop(format!("source has canceled the recovery: {message}"))
        }
        Some(ExceptionKind::OpenSearch(id))
            if SHARD_STATE.contains(&id)
                || id == INDEX_NOT_FOUND
                || id == SHARD_NOT_FOUND
                || id == DELAY_RECOVERY =>
        {
            After::Retry(RETRY_STATE)
        }
        Some(ExceptionKind::OpenSearch(id)) if CONNECT_TRANSPORT.contains(&id) => {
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
    /// Recoveries of `local`'s copies, asking through `caller`; a
    /// primary's other calls go through `peers`.
    pub(crate) fn new(
        committed: Arc<Committed>,
        local: String,
        (caller, peers): (Arc<dyn StartCall>, Arc<dyn super::peers::PeerCall>),
    ) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        Self {
            committed,
            local,
            caller,
            peers,
            next_id: AtomicI64::new(1),
            nonce,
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
        // ALLOC: the two nodes, once an attempt.
        let source = nodes.get(primary.current_node_id.as_deref()?)?.clone();
        // ALLOC: as above.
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
        loop {
            let after = match self.attempt(copy, slot) {
                Ok(()) => return Outcome::Done,
                Err(after) => after,
            };
            if !self.still_assigned(copy) {
                drop(lock(slot).shut(false));
                return Outcome::Failed("the copy is no longer assigned here".to_owned());
            }
            let wait = match after {
                After::Retry(wait) => wait,
                After::Drop(why) => {
                    drop(lock(slot).shut(false));
                    oss_obs::info!(
                        "a stock replica's recovery was given up",
                        index = copy.shard.index.name.as_str(),
                        shard = copy.shard.id,
                        why = why.as_str()
                    );
                    return Outcome::Dropped;
                }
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
            };
            let until = Instant::now()
                .checked_add(wait)
                .unwrap_or_else(Instant::now);
            while Instant::now() < until && !self.committed.is_closed() {
                thread::sleep(TICK);
            }
        }
    }

    /// Whether the attempt under way on `slot` has gone `ACTIVITY` with no
    /// request from the primary; a slot busy with one is active.
    fn inactive(slot: &Mutex<Slot>) -> bool {
        slot.try_lock().is_ok_and(|held| {
            held.job
                .as_ref()
                .is_some_and(|job| job.active_at.elapsed() > ACTIVITY)
        })
    }

    /// One attempt: a new recovery over the directory, asked of the
    /// primary. The copy still assigned is checked under the slot's lock,
    /// so a copy the data plane let go meanwhile never opens its directory
    /// again.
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
            if !self.still_assigned(copy) {
                return Err(After::Fail(
                    "the copy is no longer assigned here".to_owned(),
                ));
            }
            // ALLOC: one name a recovery attempt.
            let files = format!("{:x}.{recovery_id}", self.nonce);
            let start = held
                .begin_recovery(mapping, (copy.primary_term, &files), true)
                .map_err(After::Fail)?;
            held.job = Some(Job::new(recovery_id));
            start
        };
        let request = StartRecoveryRequest {
            parent: TaskId::EMPTY,
            recovery_id,
            // ALLOC: the request's fields, once an attempt.
            shard: copy.shard.clone(),
            // ALLOC: as above.
            target_allocation_id: copy.allocation_id.clone(),
            // ALLOC: as above.
            source_node: source.clone(),
            target_node: target,
            metadata: start.metadata,
            primary_relocation: false,
            starting_seq_no: start.starting_seq_no,
        };
        let give_up = || Self::inactive(slot) || !self.still_assigned(copy);
        self.caller
            .start(&source, &request, &give_up)
            .map_err(|e| match e {
                CallError::Timeout if Self::inactive(slot) => After::Fail(format!(
                    "no request from the primary for {} minutes",
                    ACTIVITY.as_secs() / 60
                )),
                e => after(&e),
            })?;
        lock(slot).finish_recovery().map_err(After::Fail)
    }
}
