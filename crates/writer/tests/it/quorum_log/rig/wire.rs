//! What the quorum log's peer calls would take on the wire: each call the
//! link carries is encoded as the transport would send it (fixed and
//! variable header with the signed MAC header, then the message) and its
//! answer likewise, and the bytes are counted by kind. For measurement 4
//! of docs/specs/ebs-quorum-measure; off unless a link is given one.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_quorum_log::{ReadAnswer, ReadEnd, ReadRange, Refusal, Run, RunAnswer, Sealed};
use oss_transport::actions::quorum_log::{
    APPEND_ACTION, LogFailure, LogRead, LogReadEnd, LogReadRequest, LogReadResponse, READ_ACTION,
    RECOVER_ACTION, RunRequest, RunResponse, SEAL_ACTION, SealRequest, SealResponse,
};
use oss_transport::auth::{AuthConfig, Authenticator, MAC_HEADER, SecretSource, Secrets};
use oss_transport::frame::{self, FrameMeta, Status, VariableHeader};
use oss_transport::stream::{Output, TaskId};
use oss_transport::version::WireVersion;

/// A writer's node id and process identity as long as a deployment's
/// (`node_id/ephemeral_id`, the ephemeral id as a node makes it: start
/// millis and pid in hex); the rig's own names are shorter.
const NODE: &str = "writer-node-001";
const SENDER: &str = "writer-node-001/18f9c2a4b7e-1f3a";
const RECIPIENT: &str = "writer-node-002/18f9c2a4b81-2b4c";

/// The kinds of call counted.
#[derive(Clone, Copy)]
pub(in super::super) enum Kind {
    Append,
    Recover,
    Read,
    Seal,
}

/// Calls, request bytes and answer bytes of one kind.
#[derive(Default)]
pub(in super::super) struct Tally {
    pub(in super::super) calls: AtomicU64,
    pub(in super::super) request: AtomicU64,
    pub(in super::super) answer: AtomicU64,
}

impl Tally {
    /// Calls, request bytes and answer bytes so far.
    pub(in super::super) fn get(&self) -> (u64, u64, u64) {
        (
            self.calls.load(Ordering::Relaxed),
            self.request.load(Ordering::Relaxed),
            self.answer.load(Ordering::Relaxed),
        )
    }
}

struct Key;

impl SecretSource for Key {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::new(Secrets {
            generation: 1,
            current: "ab".repeat(32),
            previous: None,
            rotated_at_millis: 0,
        }))
    }

    fn refresh(&self) {}
}

/// Encodes each call and answer as the transport would, counting bytes.
pub(in super::super) struct Wire {
    auth: Authenticator,
    tallies: [Tally; 4],
}

impl Default for Wire {
    fn default() -> Self {
        Self {
            auth: Authenticator::new(
                AuthConfig {
                    identity: SENDER.to_owned(),
                    window_millis: 60_000,
                    replay_capacity: 1,
                },
                Arc::new(Key),
                Arc::new(|| 1_765_000_000_000),
            ),
            tallies: Default::default(),
        }
    }
}

impl Wire {
    /// The counts of one kind.
    pub(in super::super) fn tally(&self, kind: Kind) -> &Tally {
        &self.tallies[kind as usize]
    }

    /// A request frame's bytes: `message` under the signed header.
    fn request(&self, action: &str, message: &[u8]) -> u64 {
        let mac = self.auth.sign(action, message, RECIPIENT, &[]).unwrap();
        let variable = VariableHeader {
            request_headers: vec![(MAC_HEADER.to_owned(), mac)],
            action: action.to_owned(),
            ..VariableHeader::default()
        };
        framed(Status::request(false, false), &variable, message)
    }

    fn count(&self, kind: Kind, request: u64, answer: &[u8]) {
        let t = self.tally(kind);
        t.calls.fetch_add(1, Ordering::Relaxed);
        t.request.fetch_add(request, Ordering::Relaxed);
        let answer = framed(
            Status::response(false, false, false),
            &VariableHeader::default(),
            answer,
        );
        t.answer.fetch_add(answer, Ordering::Relaxed);
    }

    /// An append or recover run and its answer.
    pub(in super::super) fn run(&self, kind: Kind, run: &Run<'_>, answer: &RunAnswer) {
        let ask = RunRequest {
            parent: TaskId::EMPTY,
            writer: NODE.to_owned(),
            epoch: run.epoch,
            incarnation: run.incarnation,
            start: run.start,
            first: run.first,
            lac: run.lac,
            trim: run.trim,
            frames: run.frames.to_vec(),
        };
        let action = match kind {
            Kind::Recover => RECOVER_ACTION,
            _ => APPEND_ACTION,
        };
        let message = encode(|out| ask.write(out));
        let request = self.request(action, &message);
        let reply = RunResponse {
            through: answer.through,
            failure: answer.refusal.clone().map(failure),
        };
        self.count(kind, request, &encode(|out| reply.write(out)));
    }

    /// A read and its answer, whose entries are in `out`.
    pub(in super::super) fn read(
        &self,
        range: &ReadRange<'_>,
        incarnation: Option<[u8; 16]>,
        answer: &Result<ReadAnswer, Refusal>,
        replica: [u8; 16],
        out: &[u8],
    ) {
        let ask = LogReadRequest {
            parent: TaskId::EMPTY,
            writer: NODE.to_owned(),
            epoch: range.epoch,
            incarnation,
            from: range.from,
            to: range.to,
            max_bytes: u32::try_from(range.max_bytes).unwrap_or(u32::MAX),
            headers: range.headers,
        };
        let request = self.request(READ_ACTION, &encode(|out| ask.write(out)));
        let reply = LogReadResponse(match answer {
            Ok(read) => Ok(LogRead {
                incarnation: replica,
                entries: read
                    .entries
                    .iter()
                    .map(|(n, r)| (*n, out.get(r.clone()).unwrap_or_default()))
                    .collect(),
                end: match read.end {
                    ReadEnd::Done => LogReadEnd::Done,
                    ReadEnd::Lacks(n) => LogReadEnd::Lacks(n),
                    ReadEnd::More(n) => LogReadEnd::More(n),
                },
            }),
            Err(refusal) => Err(failure(refusal.clone())),
        });
        self.count(Kind::Read, request, &encode(|out| reply.write(out)));
    }

    /// A seal and its answer.
    pub(in super::super) fn seal(&self, epoch: u64, answer: &Result<Sealed, Refusal>) {
        let ask = SealRequest {
            parent: TaskId::EMPTY,
            writer: NODE.to_owned(),
            epoch,
        };
        let request = self.request(SEAL_ACTION, &encode(|out| ask.write(out)));
        let reply = SealResponse(match answer {
            Ok(s) => Ok(oss_transport::actions::quorum_log::Sealed {
                last: s.last,
                lac: s.lac,
                start: s.start,
                trim: s.trim,
                incarnation: s.incarnation,
            }),
            Err(refusal) => Err(failure(refusal.clone())),
        });
        self.count(Kind::Seal, request, &encode(|out| reply.write(out)));
    }
}

/// A message's bytes as `write` writes them.
fn encode(
    write: impl FnOnce(&mut Output<'_>) -> Result<(), oss_transport::error::WireError>,
) -> Vec<u8> {
    let mut message = Vec::new();
    write(&mut Output::new(&mut message, usize::MAX)).unwrap();
    message
}

/// A whole frame's bytes: fixed header, `variable`, then `message`.
fn framed(status: Status, variable: &VariableHeader, message: &[u8]) -> u64 {
    let mut buf = Vec::new();
    frame::encode(
        &mut buf,
        usize::MAX,
        FrameMeta {
            request_id: 1 << 40,
            status,
            version: WireVersion::SHELL,
        },
        variable,
        |out| out.bytes(message),
    )
    .unwrap();
    buf.len() as u64
}

/// The answer a replica node sends for a refusal.
fn failure(refusal: Refusal) -> LogFailure {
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
