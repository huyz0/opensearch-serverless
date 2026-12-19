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
    /// A change of the group's members (ADR 0905). It takes effect when
    /// appended, not applied; applying it changes no register.
    Member(crate::members::MemberOp),
    /// A change of the key range the group serves (ADR 0906).
    Range(crate::range::RangeOp),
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
            Self::Member(crate::members::MemberOp::AddLearner { node, .. }) => node.len(),
            Self::Member(crate::members::MemberOp::Bootstrap { voters }) => {
                voters.len().saturating_mul(8)
            }
            Self::Member(_) => 0,
            Self::Range(crate::range::RangeOp::Init { start, end }) => start
                .len()
                .saturating_add(end.as_ref().map_or(0, String::len)),
            Self::Range(crate::range::RangeOp::Split { at, replicas, .. }) => {
                at.len().saturating_add(replicas.len().saturating_mul(8))
            }
            Self::Range(_) => 0,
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
    /// The registers with `prefix`, after `start_after`, in byte order,
    /// with each one's generation and value: see [`Reply::Values`].
    ListValues {
        /// The key prefix.
        prefix: String,
        /// Resume after this key.
        start_after: Option<String>,
        /// Stop once the keys and values taken reach this many bytes,
        /// clamped to [`MAX_VALUES_PAGE_BYTES`]; one register always comes
        /// when one is left.
        max_bytes: u64,
    },
    /// The key range the group serves now and the split it is in.
    Range,
    /// How full the group is and where it would cut: see
    /// [`Reply::SplitPoint`].
    SplitPoint,
    /// Where the keys written lately are cut in two, for a split by write
    /// rate: [`Reply::SplitPoint`] with `at` the median written key.
    WritePoint,
    /// The group's configuration: see [`Reply::Members`].
    Members,
    /// How far the leader's peers are: see [`Reply::Progress`].
    Progress,
    /// What changed after apply index `after`, for keys with `prefix`: at
    /// most `max` changes, in log order.
    Changes {
        /// The resume token: the apply index already seen (0 for none).
        after: u64,
        /// The key prefix.
        prefix: String,
        /// The most changes to return.
        max: usize,
    },
    /// What changed after apply index `after` for keys with `prefix`, held
    /// by the node up to `hold_ms` while nothing has: see
    /// [`Reply::Watched`]. `after` of `None` asks for the head.
    Watch {
        /// The resume token; `None` for the apply index now.
        after: Option<u64>,
        /// The key prefix; a prefix the group does not wholly serve is
        /// `TooOld`.
        prefix: String,
        /// The most changes to return.
        max: usize,
        /// How long the node may hold the answer while nothing changed,
        /// clamped to [`MAX_WATCH_HOLD_MS`].
        hold_ms: u64,
    },
}

/// The most key and value bytes a [`Query::ListValues`] page takes before
/// it stops; the register that crosses it still comes, so a page is at
/// most this plus one register.
pub const MAX_VALUES_PAGE_BYTES: u64 = 4 << 20;

/// The longest a [`Query::Watch`] is held.
pub const MAX_WATCH_HOLD_MS: u64 = 20_000;

/// One register's change as applied: the entry's log index and the
/// generation the register holds now, or `None` when it was deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The index of the entry that changed it.
    pub index: u64,
    /// The register's key.
    pub key: String,
    /// Its generation after the change; `None` for a delete.
    pub generation: Option<u64>,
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
    /// The answer to [`Query::ListValues`]: registers with their generation
    /// and value, in byte order, and whether more match after the last.
    Values {
        /// Key, generation and value of each register.
        entries: Vec<(String, u64, Vec<u8>)>,
        /// Whether more registers match after the last.
        truncated: bool,
    },
    /// The changes after a resume token, and the token to ask with next:
    /// the last change's index when the page is full, else the apply index
    /// the answer is current to.
    Changes {
        /// The changes, in log order.
        events: Vec<Change>,
        /// Where to resume.
        token: u64,
    },
    /// The answer to [`Query::Watch`]: the changes after its token, and the
    /// token to ask with next. When `more` is false nothing else under the
    /// prefix changed up to `token`; when true the page was cut and `token`
    /// is its last change's index.
    Watched {
        /// The changes, in log order.
        events: Vec<Change>,
        /// Where to resume.
        token: u64,
        /// Whether the page was cut.
        more: bool,
    },
    /// The resume token is older than the changes kept: take the feed's head
    /// (a `max` of 0), list the registers again and resume from that head.
    TooOld,
    /// The range the group serves and its pending split (the answer to
    /// [`Query::Range`]).
    Range(Box<crate::range::RangeState>),
    /// The answer to [`Query::Members`]: a byte that is 1 while a member
    /// change is appended and not committed, then the configuration as
    /// [`crate::members::Members::encode`] writes it.
    Members(Vec<u8>),
    /// The answer to [`Query::Progress`], from the leader: its last log
    /// index, and for each peer the highest index it is known to hold and
    /// whether it answered within the last election timeout.
    Progress {
        /// The leader's last log index.
        last: u64,
        /// `(peer, matched index, heard lately)`.
        peers: Vec<(crate::NodeId, u64, bool)>,
    },
    /// The answer to [`Query::SplitPoint`].
    SplitPoint {
        /// Bytes the registers are charged.
        used: u64,
        /// The most bytes the group holds.
        max: u64,
        /// The first key of the upper half when the bytes are cut in two at
        /// a directory boundary (a `/` boundary the keys change at); `None`
        /// when the group holds too few keys to cut.
        at: Option<String>,
    },
    /// The write was refused by a check that is the same on every replica
    /// (a bad key or value, a full store, a generation out of range).
    Refused(&'static str),
    /// **Definite:** the key is outside the range this group serves now;
    /// nothing was applied. The client refreshes its map and asks again.
    WrongRange {
        /// First key served.
        start: String,
        /// First key not served; `None` for no end.
        end: Option<String>,
        /// The log index of the last change of the bounds.
        epoch: u64,
    },
    /// **Definite:** the key is in the part of a split that is frozen
    /// while its child group is made; nothing was applied.
    Moving {
        /// First key of the upper half.
        at: String,
        /// The child group.
        child: u64,
    },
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
            Self::Member(crate::members::MemberOp::AddLearner { id, node }) => {
                mix(mix(h, b"ma"), node.as_bytes()) ^ id.rotate_left(13)
            }
            Self::Member(crate::members::MemberOp::Bootstrap { voters }) => voters
                .iter()
                .fold(mix(h, b"mb"), |h, v| (h ^ v).wrapping_mul(0x0100_0000_01b3)),
            Self::Member(crate::members::MemberOp::Promote { id }) => {
                mix(h, b"mp") ^ id.rotate_left(13)
            }
            Self::Member(crate::members::MemberOp::Remove { id }) => {
                mix(h, b"mr") ^ id.rotate_left(13)
            }
            Self::Range(crate::range::RangeOp::Init { start, end }) => mix(
                mix(mix(h, b"ri"), start.as_bytes()),
                end.as_deref().unwrap_or("\u{0}").as_bytes(),
            ),
            Self::Range(crate::range::RangeOp::Split {
                at,
                child,
                replicas,
            }) => replicas.iter().fold(
                mix(mix(h, b"rs"), at.as_bytes()) ^ child.rotate_left(5),
                |h, r| (h ^ r).wrapping_mul(0x0100_0000_01b3),
            ),
            Self::Range(crate::range::RangeOp::Shrink { child }) => {
                mix(h, b"rk") ^ child.rotate_left(5)
            }
            Self::Range(crate::range::RangeOp::CancelSplit { child }) => {
                mix(h, b"rc") ^ child.rotate_left(5)
            }
        }
    }
}
