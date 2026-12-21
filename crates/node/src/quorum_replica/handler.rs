//! [`ReplicaHandler`]: decodes each quorum log action, asks the replica,
//! and answers with its outcome, a read's answer reserved from the
//! transport pool first.

use std::sync::Arc;

use oss_mem::{MemoryBudget, Pool};
use oss_quorum_log::{QuorumReplica, ReadEnd, ReadRange, Refusal, Run, RunAnswer};
use oss_transport::actions::quorum_log::{
    self as wire, IncarnationRequest, IncarnationResponse, LogFailure, LogRead, LogReadEnd,
    LogReadRequest, LogReadResponse, RunRequest, RunResponse, SealRequest, SealResponse,
};
use oss_transport::error::WireError;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::{ReplicaSlot, State};

// The wire's bounds are the replica's.
const _: () = assert!(wire::MAX_RUN_ENTRIES == oss_quorum_log::MAX_RUN_ENTRIES);
const _: () = assert!(wire::MAX_RUN_BYTES == oss_quorum_log::MAX_RUN_BYTES);
const _: () = assert!(wire::MAX_READ_BYTES == oss_quorum_log::MAX_READ_BYTES);
const _: () = assert!(wire::MAX_READ_ENTRIES == oss_quorum_log::MAX_READ_ENTRIES);
const _: () = assert!(wire::MAX_FRAME == oss_quorum_log::MAX_FRAME);
// `clamp` below needs its lower bound at most its upper one.
const _: () = assert!(wire::MAX_FRAME <= wire::MAX_READ_BYTES);
const _: () = assert!(wire::MAX_WRITER_NAME == oss_quorum_log::MAX_WRITER_NAME);
const _: () = assert!(wire::READ_ENTRY_OVERHEAD == oss_quorum_log::READ_ENTRY_OVERHEAD);

/// The most a read answer takes beside its entries: status, incarnation,
/// count and end.
const ANSWER_HEADER: usize = 64;

/// Answers every `internal:serverless/log/*` action from a slot.
#[derive(Clone)]
pub struct ReplicaHandler {
    slot: Arc<ReplicaSlot>,
    budget: MemoryBudget,
}

impl ReplicaHandler {
    /// Answers from `slot`, reserving read answers from `budget`'s transport
    /// pool.
    #[must_use]
    pub fn new(slot: Arc<ReplicaSlot>, budget: MemoryBudget) -> Self {
        Self { slot, budget }
    }
}

fn bad(_: WireError) -> RemoteException {
    RemoteException::status("malformed quorum log request", "BAD_REQUEST")
}

fn unwritable(_: WireError) -> RemoteException {
    RemoteException::status("quorum log answer", "INTERNAL_SERVER_ERROR")
}

pub(super) fn failure(refusal: Refusal) -> LogFailure {
    match refusal {
        Refusal::Fenced { floor, highest } => LogFailure::Fenced { floor, highest },
        Refusal::WrongIncarnation => LogFailure::WrongIncarnation,
        Refusal::Gap { last } => LogFailure::Gap { last },
        Refusal::Mismatch => LogFailure::Mismatch,
        Refusal::NotSealed => LogFailure::NotSealed,
        Refusal::Trimmed { trim } => LogFailure::Trimmed { trim },
        Refusal::BelowStart { start } => LogFailure::BelowStart { start },
        Refusal::TooLarge => LogFailure::TooLarge,
        Refusal::Full => LogFailure::Full,
        Refusal::Invalid => LogFailure::Invalid,
        Refusal::Corrupt => LogFailure::Corrupt,
        Refusal::Broken => LogFailure::Broken,
    }
}

/// The outcome's place in the counts: 0 for success, else its status code.
fn outcome(f: Option<&LogFailure>) -> usize {
    match f {
        None => 0,
        Some(LogFailure::Fenced { .. }) => 1,
        Some(LogFailure::WrongIncarnation) => 2,
        Some(LogFailure::Gap { .. }) => 3,
        Some(LogFailure::Mismatch) => 4,
        Some(LogFailure::NotSealed) => 5,
        Some(LogFailure::Trimmed { .. }) => 6,
        Some(LogFailure::BelowStart { .. }) => 7,
        Some(LogFailure::TooLarge) => 8,
        Some(LogFailure::Full) => 9,
        Some(LogFailure::Invalid) => 10,
        Some(LogFailure::Corrupt) => 11,
        Some(LogFailure::Broken) => 12,
        Some(LogFailure::Off) => 13,
        Some(LogFailure::Starting) => 14,
    }
}

impl Handler for ReplicaHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let action = wire::ACTIONS
            .iter()
            .position(|a| *a == request.action)
            .ok_or_else(|| RemoteException::status("unknown quorum log action", "BAD_REQUEST"))?;
        let mut input = Input::new(request.message);
        let replica = match self.slot.state() {
            State::Open(r) => Ok(r),
            State::Starting => Err(LogFailure::Starting),
            State::Off | State::Unprovable => Err(LogFailure::Off),
        };
        let failed = match request.action {
            wire::INCARNATION_ACTION => {
                IncarnationRequest::read(&mut input).map_err(bad)?;
                // A leaving node takes no new epoch (docs/specs/ebs-drain-quorum).
                let answer = IncarnationResponse(if self.slot.leaving() {
                    Err(LogFailure::Off)
                } else {
                    replica.map(|r| r.incarnation())
                });
                answer.write(out).map_err(unwritable)?;
                answer.0.err()
            }
            wire::APPEND_ACTION | wire::RECOVER_ACTION => {
                let ask = RunRequest::read(&mut input).map_err(bad)?;
                let recover = request.action == wire::RECOVER_ACTION;
                let answer = match replica {
                    // A leaving node takes no epoch it does not hold yet,
                    // whatever a writer's lease view says.
                    Ok(r) if !recover && self.slot.leaving() && !holds(&r, &ask) => RunResponse {
                        through: None,
                        failure: Some(LogFailure::Off),
                    },
                    Ok(r) => run(&r, &ask, recover),
                    Err(f) => RunResponse {
                        through: None,
                        failure: Some(f),
                    },
                };
                answer.write(out).map_err(unwritable)?;
                answer.failure
            }
            wire::SEAL_ACTION => {
                let ask = SealRequest::read(&mut input).map_err(bad)?;
                let answer = SealResponse(replica.and_then(|r| {
                    r.seal(&ask.writer, ask.epoch)
                        .map(|s| wire::Sealed {
                            last: s.last,
                            lac: s.lac,
                            start: s.start,
                            trim: s.trim,
                            incarnation: s.incarnation,
                        })
                        .map_err(failure)
                }));
                answer.write(out).map_err(unwritable)?;
                answer.0.err()
            }
            _ => {
                let ask = LogReadRequest::read(&mut input).map_err(bad)?;
                match replica {
                    Ok(r) => self.read(&r, &ask, out)?,
                    Err(f) => {
                        LogReadResponse(Err(f.clone()))
                            .write(out)
                            .map_err(unwritable)?;
                        Some(f)
                    }
                }
            }
        };
        self.slot.count(action, outcome(failed.as_ref()));
        Ok(())
    }
}

/// Whether `r` holds an entry of the asked writer's epoch: a list of the
/// writers held, read only while the node leaves.
fn holds(r: &QuorumReplica, ask: &RunRequest<'_>) -> bool {
    r.held_epochs()
        .iter()
        .any(|h| *h.writer == *ask.writer && h.epochs.contains(&ask.epoch))
}

fn run(r: &QuorumReplica, ask: &RunRequest<'_>, recover: bool) -> RunResponse {
    let run = Run {
        writer: &ask.writer,
        epoch: ask.epoch,
        incarnation: ask.incarnation,
        start: ask.start,
        first: ask.first,
        lac: ask.lac,
        trim: ask.trim,
        frames: &ask.frames,
    };
    let RunAnswer { through, refusal } = if recover {
        r.recover_run(&run)
    } else {
        r.append_run(&run)
    };
    RunResponse {
        through,
        failure: refusal.map(failure),
    }
}

impl ReplicaHandler {
    /// Reads into a buffer reserved, with the answer's other copies, from
    /// the transport pool; answers busy when the reservation fails.
    fn read(
        &self,
        r: &QuorumReplica,
        ask: &LogReadRequest,
        out: &mut Output<'_>,
    ) -> Result<Option<LogFailure>, RemoteException> {
        if ask.incarnation.is_some_and(|id| id != r.incarnation()) {
            let f = LogFailure::WrongIncarnation;
            LogReadResponse(Err(f.clone()))
                .write(out)
                .map_err(unwritable)?;
            return Ok(Some(f));
        }
        // The replica answers at most `max_bytes` (entries' overhead
        // included), or its first entry alone, which may be a whole frame.
        let answer_bound = (ask.max_bytes as usize)
            .clamp(wire::MAX_FRAME, wire::MAX_READ_BYTES)
            .saturating_add(wire::READ_ENTRY_OVERHEAD);
        // A headers read also reads each entry whole into one scratch
        // buffer, at most a frame.
        let bound = if ask.headers {
            answer_bound.saturating_add(wire::MAX_FRAME)
        } else {
            answer_bound
        };
        let busy = |_| RemoteException::status("quorum log read over budget", "TOO_MANY_REQUESTS");
        let _buffer = self
            .budget
            .try_reserve(Pool::Transport, bound)
            .map_err(busy)?;
        // ALLOC: the read's answer, at most `bound`, reserved above.
        let mut buf = Vec::new();
        let range = ReadRange {
            writer: &ask.writer,
            epoch: ask.epoch,
            from: ask.from,
            to: ask.to,
            max_bytes: ask.max_bytes as usize,
            headers: ask.headers,
        };
        let answer = match r.read(&range, &mut buf) {
            Ok(read) => {
                // ALLOC: one entry a frame read, at most MAX_READ_ENTRIES.
                let entries = read
                    .entries
                    .iter()
                    .map(|(o, at)| (*o, buf.get(at.clone()).unwrap_or_default()))
                    .collect();
                let end = match read.end {
                    ReadEnd::Done => LogReadEnd::Done,
                    ReadEnd::Lacks(o) => LogReadEnd::Lacks(o),
                    ReadEnd::More(o) => LogReadEnd::More(o),
                };
                LogReadResponse(Ok(LogRead {
                    incarnation: r.incarnation(),
                    entries,
                    end,
                }))
            }
            Err(refusal) => LogReadResponse(Err(failure(refusal))),
        };
        // The message is sized once, to the answer read; the server reserves
        // a large one again with its frame until sent.
        let size = ANSWER_HEADER.saturating_add(match &answer.0 {
            Ok(read) => read
                .entries
                .iter()
                .map(|(_, f)| f.len().saturating_add(wire::READ_ENTRY_OVERHEAD))
                .sum(),
            Err(_) => 0,
        });
        let _message = self
            .budget
            .try_reserve(Pool::Transport, size)
            .map_err(busy)?;
        out.reserve(size).map_err(unwritable)?;
        answer.write(out).map_err(unwritable)?;
        Ok(answer.0.err())
    }
}
