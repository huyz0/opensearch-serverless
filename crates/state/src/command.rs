//! What a client asks of the group and what it is told back.

use oss_blob::register::SwapOutcome;

/// A node's id within one group: its position among the voters.
pub type NodeId = u64;

/// One change to the registers, as it sits in a log entry. Applying it is
/// deterministic: every replica reaches the same answer, so the random
/// first generation of a register is drawn by the leader (`rand`) and
/// travels in the entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Starts a term: changes nothing.
    Noop,
    /// Creates the register if there is none.
    Create {
        /// The register's key.
        key: String,
        /// Its value.
        value: Vec<u8>,
        /// The leader's draw for the first generation.
        rand: u64,
    },
    /// Replaces the value if the register holds generation `expected`
    /// ([`oss_blob::register::ABSENT_GENERATION`] for none).
    Swap {
        /// The register's key.
        key: String,
        /// The generation the caller read.
        expected: u64,
        /// The new value.
        value: Vec<u8>,
        /// The leader's draw, used only when `expected` is absent.
        rand: u64,
    },
    /// Deletes the register if it holds generation `expected`.
    Delete {
        /// The register's key.
        key: String,
        /// The generation the caller read.
        expected: u64,
    },
}

impl Op {
    /// Bytes this operation holds in a log entry, for the bounds on a
    /// message and on what a leader keeps uncommitted.
    pub fn bytes(&self) -> usize {
        let body = match self {
            Self::Noop => 0,
            Self::Create { key, value, .. } | Self::Swap { key, value, .. } => {
                key.len().saturating_add(value.len())
            }
            Self::Delete { key, .. } => key.len(),
        };
        body.saturating_add(24)
    }
}

/// A read-only question, answered from the leader's state after a
/// ReadIndex round.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    /// One register.
    Get {
        /// The register's key.
        key: String,
    },
    /// Up to `max` keys with `prefix`, after `start_after`, in byte order.
    List {
        /// The key prefix.
        prefix: String,
        /// Resume after this key.
        start_after: Option<String>,
        /// The page size.
        max: usize,
    },
}

/// The answer to one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// A no-op entry applied.
    Done,
    /// A create or swap: applied, or refused with the generation held.
    Swap(SwapOutcome),
    /// A conditional delete: whether it applied.
    Deleted(bool),
    /// A register: its generation and value, or none.
    Value(Option<(u64, Vec<u8>)>),
    /// A page of keys with each register's stored length (generation plus
    /// value), and whether more follow.
    Page {
        /// The keys and lengths.
        keys: Vec<(String, u64)>,
        /// Whether more keys match after the last.
        truncated: bool,
    },
    /// The write was refused by a check that is the same on every replica
    /// (a bad key or value, a full store, a generation out of range).
    Refused(&'static str),
    /// **Definite:** this node is not the leader and did nothing; try the
    /// hinted node or any other.
    NotLeader(Option<NodeId>),
    /// **Definite:** the leader holds too much uncommitted; nothing was
    /// proposed.
    Busy,
    /// **Ambiguous:** the write was proposed and leadership was lost before
    /// its fate was known; it may apply later or never. Read before
    /// deciding again (ADR 0007).
    Ambiguous,
}

impl Op {
    /// A hash of the operation, folded into a replica's digest of what it
    /// applied so a simulation can compare replicas.
    pub fn fingerprint(&self) -> u64 {
        fn mix(h: u64, bytes: &[u8]) -> u64 {
            bytes
                .iter()
                .fold(h, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
        }
        let h = 0xcbf2_9ce4_8422_2325_u64;
        match self {
            Self::Noop => mix(h, b"n"),
            Self::Create { key, value, rand } => {
                mix(mix(mix(h, b"c"), key.as_bytes()), value) ^ rand
            }
            Self::Swap {
                key,
                expected,
                value,
                rand,
            } => mix(mix(mix(h, b"s"), key.as_bytes()), value) ^ rand ^ expected.rotate_left(7),
            Self::Delete { key, expected } => {
                mix(mix(h, b"d"), key.as_bytes()) ^ expected.rotate_left(11)
            }
        }
    }
}
