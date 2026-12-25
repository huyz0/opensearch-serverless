//! The quorum log's calls to a peer's replica over the transport
//! (docs/specs/ebs-quorum-writer W7): signed as every node-to-node request
//! is, to the process the peer's lease names, each bounded by a deadline.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_format::NodeLease;
use oss_mem::{MemoryBudget, Pool};
use oss_quorum_log::{ReadAnswer, ReadRange, Refusal, Run, RunAnswer, Sealed};
use oss_transport::actions::quorum_log::{
    APPEND_ACTION, INCARNATION_ACTION, IncarnationRequest, IncarnationResponse, LogFailure,
    MAX_RUN_ENTRIES, MAX_WRITER_NAME, RunRequest, RunResponse,
};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::{Input, Output, TaskId};
use oss_writer::log::quorum::{LogPeer, PeerError};

mod fleet;
#[cfg(all(feature = "reader", feature = "writer"))]
pub mod force;
mod readers;
mod sealing;
mod stats;

pub use fleet::{Fresh, LeaseClock, LeasePeers};
pub use readers::{QuorumReaders, SealTimeoutNow};
pub use stats::{AfterRoll, Unpublished, section};

/// Room for a run's fields beside its frames: the writer name, the
/// numbers, and one length a frame.
const RUN_OVERHEAD: usize = MAX_WRITER_NAME + 256 + MAX_RUN_ENTRIES * 10;

/// The longest a call may wait.
const MAX_TIMEOUT: Duration = Duration::from_secs(60);

/// The process a node id names now, from its live lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerProcess {
    /// The node id.
    pub node_id: String,
    /// The process's ephemeral id.
    pub ephemeral_id: String,
    /// Its transport address.
    pub address: SocketAddr,
    /// The zone its lease declares, when it declares one.
    pub zone: Option<std::sync::Arc<str>>,
}

impl PeerProcess {
    /// The process `lease` names; `None` when its address does not parse.
    #[must_use]
    pub fn of(lease: &NodeLease) -> Option<Self> {
        Some(Self {
            // ALLOC: the ids, one lookup.
            node_id: lease.node_id.clone(),
            // ALLOC: the ids, one lookup.
            ephemeral_id: lease.ephemeral_id.clone(),
            address: lease.address.parse().ok()?,
            // ALLOC: the zone's name, one lookup.
            zone: lease.zone().map(std::sync::Arc::from),
        })
    }
}

/// The live process of a node, by id. It must answer from memory, without
/// blocking: the call's deadline starts after it.
pub type LeaseOf = dyn Fn(&str) -> Option<PeerProcess> + Send + Sync;

/// Quorum log calls over the transport client, signed.
pub struct TransportLogPeer {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    lease_of: Box<LeaseOf>,
    timeout: Duration,
    budget: MemoryBudget,
    stale: Option<Box<StaleView>>,
}

/// Told the node a call found another process at the address its lease
/// names.
pub type StaleView = dyn Fn(&str) + Send + Sync;

impl TransportLogPeer {
    /// Calls through `client`, signed with `auth`, to the process
    /// `lease_of` names, each answered within `timeout` (at most a
    /// minute) or failed; a run's message is reserved from `budget`'s
    /// transport pool before it is built.
    #[must_use]
    pub fn new(
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        lease_of: Box<LeaseOf>,
        timeout: Duration,
        budget: MemoryBudget,
    ) -> Self {
        Self {
            client,
            auth,
            lease_of,
            timeout: timeout.min(MAX_TIMEOUT),
            budget,
            stale: None,
        }
    }

    /// Calls `stale` with the node each time a call finds another process
    /// at the address the node's lease names: the view still lists a
    /// restarted peer's old process, until that lease runs out
    /// (docs/specs/ebs-quorum-writer W5).
    #[must_use]
    pub fn on_stale_view(mut self, stale: Box<StaleView>) -> Self {
        self.stale = Some(stale);
        self
    }

    /// One signed call, its answer decoded in place by `read`.
    fn call<T>(
        &self,
        node: &str,
        action: &'static str,
        message: &[u8],
        read: impl FnOnce(&[u8]) -> Result<T, PeerError>,
    ) -> Result<T, PeerError> {
        let lease = (self.lease_of)(node).ok_or_else(|| failed("no live lease"))?;
        let mac = self
            .auth
            .sign(
                action,
                message,
                &identity(&lease.node_id, &lease.ephemeral_id),
                &[],
            )
            .ok_or_else(|| failed("no transport secret to sign with"))?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address: lease.address,
            ephemeral_id: Some(lease.ephemeral_id),
            zone: lease.zone.clone(),
        };
        let call = Call {
            action,
            headers: &headers,
            compress: false,
            deadline: Instant::now()
                .checked_add(self.timeout)
                .unwrap_or_else(Instant::now),
        };
        match self.client.call(&peer, call, |out| out.bytes(message)) {
            Ok(answer) => read(answer.message()),
            // A node without the action (an older or Java node) runs no
            // replica.
            Err(CallError::Remote(e)) if e.is_action_not_found() => Err(PeerError::Off),
            Err(e) => {
                if let Some(stale) = self.stale.as_ref().filter(|_| view_is_stale(&e)) {
                    stale(node);
                }
                // ALLOC: error path; one message.
                Err(PeerError::Failed(format!("{e:?}")))
            }
        }
    }
}

/// Whether `e` says the lease view names a process that no longer answers
/// at its address.
fn view_is_stale(e: &CallError) -> bool {
    matches!(e, CallError::WrongPeer(_) | CallError::OtherVersion(_))
}

impl LogPeer for TransportLogPeer {
    fn incarnation(&self, node: &str) -> Result<[u8; 16], PeerError> {
        // ALLOC: the request, a few bytes.
        let mut message = Vec::new();
        IncarnationRequest::default()
            .write(&mut Output::new(&mut message, RUN_OVERHEAD))
            .map_err(|_| failed("could not write the request"))?;
        let answer = self.call(node, INCARNATION_ACTION, &message, |reply| {
            IncarnationResponse::read(&mut Input::new(reply))
                .map_err(|_| failed("a malformed answer"))
        })?;
        match answer.0 {
            Ok(id) => Ok(id),
            Err(LogFailure::Off) => Err(PeerError::Off),
            Err(LogFailure::Starting) => Err(PeerError::Starting),
            // ALLOC: error path; one message.
            Err(other) => Err(PeerError::Failed(format!("{other:?}"))),
        }
    }

    fn append_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        self.send_run(node, run, APPEND_ACTION)
    }

    fn seal(
        &self,
        node: &str,
        writer: &str,
        epoch: u64,
    ) -> Result<Result<Sealed, Refusal>, PeerError> {
        self.seal_call(node, writer, epoch)
    }

    fn read(
        &self,
        node: &str,
        range: &ReadRange<'_>,
        incarnation: Option<[u8; 16]>,
        out: &mut Vec<u8>,
    ) -> Result<Result<ReadAnswer, Refusal>, PeerError> {
        self.read_call(node, range, incarnation, out)
    }

    fn recover_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        self.recover_call(node, run)
    }
}

impl TransportLogPeer {
    /// A run of appends or recovered entries, to `action`.
    fn send_run(
        &self,
        node: &str,
        run: &Run<'_>,
        action: &'static str,
    ) -> Result<RunAnswer, PeerError> {
        // A run past the wire's bounds is the writer's error, whichever
        // peer it goes to: refused as the replica would, never retried.
        let held: usize = run.frames.iter().map(|f| f.len()).sum();
        let size = held.saturating_add(RUN_OVERHEAD);
        if run.frames.len() > MAX_RUN_ENTRIES {
            return Ok(refused(Refusal::Invalid));
        }
        let Ok(_reserved) = self.budget.try_reserve(Pool::Transport, size) else {
            return Err(failed("the transport memory pool is full"));
        };
        let ask = RunRequest {
            parent: TaskId::EMPTY,
            writer: run.writer.to_owned(),
            epoch: run.epoch,
            incarnation: run.incarnation,
            start: run.start,
            first: run.first,
            lac: run.lac,
            trim: run.trim,
            // ALLOC: one slice a frame, at most MAX_RUN_ENTRIES (checked above).
            frames: run.frames.to_vec(),
        };
        // ALLOC: the run's message, `size` bytes, reserved above.
        let mut message = Vec::with_capacity(size);
        if ask.write(&mut Output::new(&mut message, size)).is_err() {
            return Ok(refused(Refusal::Invalid));
        }
        let answer = self.call(node, action, &message, |reply| {
            RunResponse::read(&mut Input::new(reply)).map_err(|_| failed("a malformed answer"))
        })?;
        answer_of(answer)
    }
}

/// A run refused before it was sent.
fn refused(refusal: Refusal) -> RunAnswer {
    RunAnswer {
        through: None,
        refusal: Some(refusal),
    }
}

/// What a run's answer tells the writer.
fn answer_of(answer: RunResponse) -> Result<RunAnswer, PeerError> {
    let refusal = match answer.failure {
        None => None,
        Some(LogFailure::Off) => return Err(PeerError::Off),
        Some(LogFailure::Starting) => return Err(PeerError::Starting),
        Some(failure) => Some(refusal(failure)),
    };
    Ok(RunAnswer {
        through: answer.through,
        refusal,
    })
}

fn failed(why: &str) -> PeerError {
    // ALLOC: error path; one message.
    PeerError::Failed(why.to_owned())
}

/// A replica's refusal, as the wire carries it.
fn refusal(failure: LogFailure) -> Refusal {
    match failure {
        LogFailure::Fenced { floor, highest } => Refusal::Fenced { floor, highest },
        LogFailure::WrongIncarnation => Refusal::WrongIncarnation,
        LogFailure::Gap { last } => Refusal::Gap { last },
        LogFailure::Mismatch => Refusal::Mismatch,
        LogFailure::NotSealed => Refusal::NotSealed,
        LogFailure::Trimmed { trim } => Refusal::Trimmed { trim },
        LogFailure::BelowStart { start } => Refusal::BelowStart { start },
        LogFailure::TooLarge => Refusal::TooLarge,
        LogFailure::Full => Refusal::Full,
        LogFailure::Invalid => Refusal::Invalid,
        LogFailure::Corrupt => Refusal::Corrupt,
        // `Off` and `Starting` never get here (`answer_of` takes them
        // first); were they to, a replica running no journal now is retried
        // later, as a broken one is.
        LogFailure::Broken | LogFailure::Off | LogFailure::Starting => Refusal::Broken,
    }
}

#[cfg(test)]
mod tests;
