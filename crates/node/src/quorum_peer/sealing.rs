//! A successor's calls to a peer's replica (docs/specs/ebs-quorum-takeover
//! T6): seal, read of a sealed epoch, and recovered runs.

use oss_mem::{MemoryBudget, Pool};
use oss_quorum_log::{ReadAnswer, ReadEnd, ReadRange, Refusal, Run, RunAnswer, Sealed};
use oss_transport::actions::quorum_log::{
    LogFailure, LogRead, LogReadEnd, LogReadRequest, LogReadResponse, MAX_READ_ANSWER_BYTES,
    MAX_READ_BYTES, READ_ACTION, RECOVER_ACTION, SEAL_ACTION, SealRequest, SealResponse,
};
use oss_transport::stream::{Input, Output, TaskId};
use oss_writer::log::quorum::PeerError;

use super::{RUN_OVERHEAD, TransportLogPeer, failed, refusal};

impl TransportLogPeer {
    pub(super) fn seal_call(
        &self,
        node: &str,
        writer: &str,
        epoch: u64,
    ) -> Result<Result<Sealed, Refusal>, PeerError> {
        let ask = SealRequest {
            parent: TaskId::EMPTY,
            // ALLOC: the writer's name, once a call.
            writer: writer.to_owned(),
            epoch,
        };
        // ALLOC: the request, at most the writer name and two numbers.
        let mut message = Vec::new();
        if ask
            .write(&mut Output::new(&mut message, RUN_OVERHEAD))
            .is_err()
        {
            return Ok(Err(Refusal::Invalid));
        }
        let answer = self.call(node, SEAL_ACTION, &message, |reply| {
            SealResponse::read(&mut Input::new(reply)).map_err(|_| failed("a malformed answer"))
        })?;
        match answer.0 {
            Ok(s) => Ok(Ok(Sealed {
                last: s.last,
                lac: s.lac,
                start: s.start,
                trim: s.trim,
                incarnation: s.incarnation,
            })),
            Err(failure) => replica_refusal(failure).map(Err),
        }
    }

    pub(super) fn read_call(
        &self,
        node: &str,
        range: &ReadRange<'_>,
        incarnation: Option<[u8; 16]>,
        out: &mut Vec<u8>,
    ) -> Result<Result<ReadAnswer, Refusal>, PeerError> {
        let ask = LogReadRequest {
            parent: TaskId::EMPTY,
            // ALLOC: the writer's name, once a call.
            writer: range.writer.to_owned(),
            epoch: range.epoch,
            incarnation,
            from: range.from,
            to: range.to,
            max_bytes: u32::try_from(range.max_bytes.min(MAX_READ_BYTES)).unwrap_or(u32::MAX),
            headers: range.headers,
        };
        // ALLOC: the request, at most the writer name and a few numbers.
        let mut message = Vec::new();
        if ask
            .write(&mut Output::new(&mut message, RUN_OVERHEAD))
            .is_err()
        {
            return Ok(Err(Refusal::Invalid));
        }
        self.call(node, READ_ACTION, &message, |reply| {
            take_read(reply, range, incarnation, &self.budget, out)
        })
    }

    pub(super) fn recover_call(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        self.send_run(node, run, RECOVER_ACTION)
    }
}

/// Decodes a read answer into `out` (cleared first): the entries' ranges
/// and end, the replica's refusal, or a peer error for an answer no
/// replica gives for `range` or no room in the transport pool.
pub(super) fn take_read(
    reply: &[u8],
    range: &ReadRange<'_>,
    incarnation: Option<[u8; 16]>,
    budget: &MemoryBudget,
    out: &mut Vec<u8>,
) -> Result<Result<ReadAnswer, Refusal>, PeerError> {
    // The client bounds a frame far above any read answer: one
    // past the largest answer is not a replica's.
    if reply.len() > MAX_READ_ANSWER_BYTES {
        return Err(failed("an oversized answer"));
    }
    let answer =
        LogReadResponse::read(&mut Input::new(reply)).map_err(|_| failed("a malformed answer"))?;
    let read = match answer.0 {
        Ok(read) => read,
        Err(failure) => return replica_refusal(failure).map(Err),
    };
    if !well_formed(range, incarnation, &read) {
        return Err(failed("a malformed answer"));
    }
    let total: usize = read.entries.iter().map(|(_, b)| b.len()).sum();
    // The entries are copied out of the answer: room for them first.
    let Ok(_reserved) = budget.try_reserve(Pool::Transport, total) else {
        return Err(failed("the transport memory pool is full"));
    };
    out.clear();
    // ALLOC: the entries' bytes, at most the answer's length, reserved above.
    out.try_reserve_exact(total)
        .map_err(|_| failed("no memory for the entries"))?;
    // ALLOC: one range an entry, at most MAX_READ_ENTRIES (the wire's bound).
    let mut entries = Vec::with_capacity(read.entries.len());
    for (ordinal, bytes) in read.entries {
        let at = out.len();
        out.extend_from_slice(bytes);
        entries.push((ordinal, at..out.len()));
    }
    let end = match read.end {
        LogReadEnd::Done => ReadEnd::Done,
        LogReadEnd::Lacks(o) => ReadEnd::Lacks(o),
        LogReadEnd::More(o) => ReadEnd::More(o),
    };
    Ok(Ok(ReadAnswer { entries, end }))
}

/// A refusal the replica answered, or the peer error for a replica that
/// runs no journal.
pub(super) fn replica_refusal(failure: LogFailure) -> Result<Refusal, PeerError> {
    match failure {
        LogFailure::Off => Err(PeerError::Off),
        LogFailure::Starting => Err(PeerError::Starting),
        other => Ok(refusal(other)),
    }
}

/// Whether a read answer is one the replica could give for `range`: its
/// entries run one by one from `from` up to at most `to`, its end names
/// the ordinal after the last entry, and it comes from the incarnation
/// asked for. Recovery writes these bytes to other replicas by ordinal,
/// so a peer answering otherwise is failed, never trusted.
fn well_formed(range: &ReadRange<'_>, incarnation: Option<[u8; 16]>, read: &LogRead<'_>) -> bool {
    if incarnation.is_some_and(|id| id != read.incarnation) {
        return false;
    }
    let mut next = range.from;
    for (ordinal, _) in &read.entries {
        if *ordinal != next || *ordinal > range.to {
            return false;
        }
        next = next.saturating_add(1);
    }
    match read.end {
        LogReadEnd::Done => next > range.to,
        LogReadEnd::Lacks(o) => o == next,
        LogReadEnd::More(o) => o == next && o <= range.to,
    }
}
