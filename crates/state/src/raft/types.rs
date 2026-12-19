//! The vocabulary between a [`super::Raft`] and its host.

use crate::command::{NodeId, Op, Query, Reply};
use crate::kv::Kv;

/// Where a replica stands in its term.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Follows a leader, or waits to hear of one.
    Follower,
    /// Asking whether it could win, without changing its term.
    PreCandidate,
    /// Asking for votes in a new term.
    Candidate,
    /// Replicates the log and answers clients.
    Leader,
}

/// A deliberately planted fault, so a simulation can show it catches each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Bug {
    /// The real behaviour.
    #[default]
    None,
    /// A leader answers reads without a quorum round.
    ReadWithoutQuorum,
    /// A follower keeps an entry that conflicts with the leader's instead
    /// of replacing it.
    KeepConflicting,
    /// Replies and votes leave before their persist is synced.
    UngatedReplies,
    /// A granted vote is never written to disk.
    ForgetVote,
    /// A learner's acknowledgement counts toward a commit.
    LearnersCount,
    /// A second member change may start before the first committed.
    TwoInFlight,
    /// A member change may start before the leader committed in its term.
    NoTermGuard,
    /// A log cut does not take back the configuration of the entries it cut.
    NoRevert,
    /// A learner is promoted before it caught up.
    PromoteEarly,
    /// A member change may start while a split is pending.
    MemberDuringSplit,
    /// A split may start while a member change is uncommitted.
    SplitDuringMember,
    /// A leader commits an entry of an earlier term once a quorum holds it
    /// (the case the paper's figure 8 shows losing a committed entry).
    CommitOldTerm,
    /// A replica started from a snapshot keeps a lower term than the
    /// snapshot's (a restored group's first leader then appends entries of
    /// a lower term after it).
    TermBelowSnapshot,
    /// A leader goes quiet without checking its followers caught up, and a
    /// follower goes quiet without checking it holds what the leader does.
    QuiesceUnchecked,
    /// A quiet follower stays asleep, lease and all, when asked to vote.
    NoWakeOnVote,
    /// A host cuts its log when it hands a snapshot off to be written,
    /// before the file is on disk.
    CutBeforeSnapshotWritten,
}

/// Timers, bounds and the seed of one replica.
#[derive(Clone, Debug)]
pub struct Config {
    /// Ticks without hearing a leader before a replica asks to campaign;
    /// each replica waits a further random 0 to this many.
    pub election_ticks: u32,
    /// Ticks between a leader's heartbeats.
    pub heartbeat_ticks: u32,
    /// Most entries in one append message.
    pub max_batch_entries: usize,
    /// Most operation bytes in one append message (one entry may exceed it).
    pub max_batch_bytes: usize,
    /// Most uncommitted operation bytes a leader accepts before `Busy`.
    pub max_uncommitted_bytes: usize,
    /// Most reads a leader holds at once (waiting for a quorum round or
    /// for its term's first commit) before answering `Busy`.
    pub max_pending_reads: usize,
    /// Most changes the feed keeps for readers resuming.
    pub feed_events: usize,
    /// Most bytes of keys the feed keeps.
    pub feed_bytes: usize,
    /// Most bytes of registers the state machine holds.
    pub max_bytes: usize,
    /// Idle ticks after which a leader quiets its group (ADR 0909 P5):
    /// no heartbeats and no timers until something happens; 0 for never.
    pub quiesce_ticks: u32,
    /// Seeds the election jitter; the host gives each group its own.
    pub seed: u64,
    /// A fault to plant, for tests.
    #[cfg(any(test, feature = "sim"))]
    pub bug: Bug,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            election_ticks: 10,
            heartbeat_ticks: 2,
            max_batch_entries: 64,
            max_batch_bytes: 1 << 20,
            max_uncommitted_bytes: 64 << 20,
            max_pending_reads: 4096,
            feed_events: 100_000,
            feed_bytes: 16 << 20,
            max_bytes: 1 << 30,
            quiesce_ticks: 0,
            seed: 1,
            #[cfg(any(test, feature = "sim"))]
            bug: Bug::None,
        }
    }
}

impl Config {
    #[cfg(any(test, feature = "sim"))]
    pub(super) fn bug(&self, bug: Bug) -> bool {
        self.bug == bug
    }

    #[cfg(not(any(test, feature = "sim")))]
    pub(super) fn bug(&self, _bug: Bug) -> bool {
        false
    }
}

/// What a replica persists apart from its log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardState {
    /// The highest term seen.
    pub term: u64,
    /// Who it voted for in that term.
    pub vote: Option<NodeId>,
}

/// One log entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The term of the leader that created it.
    pub term: u64,
    /// Its position, from 1.
    pub index: u64,
    /// What it does when applied.
    pub op: Op,
}

/// A message between replicas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Msg {
    /// Would you vote for me in `term`? Changes nothing at the receiver.
    PreVote {
        /// The term the sender would campaign in.
        term: u64,
        /// The sender's last log index.
        last_index: u64,
        /// The term of the sender's last entry.
        last_term: u64,
    },
    /// The answer to a [`Msg::PreVote`].
    PreVoteReply {
        /// The asked term when granted, else the replier's own.
        term: u64,
        /// Whether the vote would be given.
        granted: bool,
    },
    /// A vote request in `term`.
    Vote {
        /// The campaign's term.
        term: u64,
        /// The candidate's last log index.
        last_index: u64,
        /// The term of the candidate's last entry.
        last_term: u64,
    },
    /// The answer to a [`Msg::Vote`].
    VoteReply {
        /// The replier's term.
        term: u64,
        /// Whether the vote was given.
        granted: bool,
    },
    /// Entries from the leader, or a heartbeat with none.
    Append {
        /// The leader's term.
        term: u64,
        /// The index before the first entry.
        prev_index: u64,
        /// The term of that entry.
        prev_term: u64,
        /// The entries.
        entries: Vec<Entry>,
        /// The leader's commit index.
        commit: u64,
        /// Echoed back, to prove leadership to a read.
        ctx: u64,
    },
    /// A piece of the snapshot file covering the log up to `index`, for a
    /// follower that fell behind the leader's log.
    SnapChunk {
        /// The leader's term.
        term: u64,
        /// The last log index the snapshot covers.
        index: u64,
        /// The term of that entry.
        snap_term: u64,
        /// Where in the file `data` starts.
        offset: u64,
        /// The bytes.
        data: Vec<u8>,
        /// Whether `data` ends the file.
        done: bool,
    },
    /// The answer to a [`Msg::SnapChunk`]: where the next piece must start.
    SnapAck {
        /// The replier's term.
        term: u64,
        /// The snapshot's last log index.
        index: u64,
        /// The offset the follower wants next.
        offset: u64,
        /// Whether the whole snapshot is installed.
        done: bool,
    },
    /// The answer to a [`Msg::Append`].
    AppendReply {
        /// The replier's term.
        term: u64,
        /// Whether the entries matched.
        success: bool,
        /// With success, the highest index now matching; else a hint at
        /// where the logs may agree.
        index: u64,
        /// The request's `ctx`.
        ctx: u64,
    },
    /// The leader goes quiet: a replica that holds, has committed and has
    /// applied everything up to `index` stops its timer until woken.
    Quiesce {
        /// The leader's term.
        term: u64,
        /// The leader's last index, committed and applied.
        index: u64,
    },
    /// The sender's node finds its replica stuck (its driver inside a
    /// batch, sync or export far too long): a quiet follower whose leader
    /// it is in `term` wakes to replace it.
    Stuck {
        /// The stuck replica's term.
        term: u64,
    },
    /// A quiet follower woken by a call or a campaign asks its leader in
    /// `term`: a live leader wakes and heartbeats before the follower's
    /// short lease runs out.
    Ping {
        /// The follower's term.
        term: u64,
    },
}

impl Msg {
    /// Bytes this message holds, for a bound on what a receiver queues.
    #[must_use]
    pub fn bytes(&self) -> usize {
        let body = match self {
            Self::Append { entries, .. } => entries.iter().fold(0_usize, |n, e| {
                n.saturating_add(e.op.bytes()).saturating_add(16)
            }),
            Self::SnapChunk { data, .. } => data.len(),
            _ => 0,
        };
        body.saturating_add(64)
    }

    pub(super) fn term(&self) -> u64 {
        match self {
            Self::PreVote { term, .. }
            | Self::PreVoteReply { term, .. }
            | Self::Vote { term, .. }
            | Self::VoteReply { term, .. }
            | Self::Append { term, .. }
            | Self::SnapChunk { term, .. }
            | Self::SnapAck { term, .. }
            | Self::AppendReply { term, .. }
            | Self::Quiesce { term, .. }
            | Self::Stuck { term }
            | Self::Ping { term } => *term,
        }
    }
}

/// What the host feeds a replica.
#[derive(Debug)]
pub enum Input {
    /// One unit of time passed.
    Tick,
    /// A message arrived.
    Recv {
        /// Its sender.
        from: NodeId,
        /// The message.
        msg: Msg,
    },
    /// A client asks for a change.
    Propose {
        /// The host's id for the request, echoed in [`Action::Respond`].
        req: u64,
        /// The change.
        op: Op,
    },
    /// A client asks a question.
    Read {
        /// The host's id for the request.
        req: u64,
        /// The question.
        query: Query,
    },
    /// The host saw the leader's node leave the fleet: a quiet follower
    /// wakes and campaigns once two heartbeats pass unheard (nothing else
    /// would wake it). No effect on a replica that is not quiet.
    LeaderGone,
    /// A caller reached this replica after it could not reach the members
    /// listed: a follower woken from quiet whose leader is one of them, and
    /// that has not heard it since, campaigns now (in the caller's order)
    /// rather than an election timeout after its ask. It still asks by
    /// pre-vote first, and no lease changes. No effect otherwise.
    LeaderUnreached {
        /// The members the caller could not reach.
        unreached: Vec<NodeId>,
        /// How many other members the caller told before this one.
        place: u32,
    },
    /// Every persist up to and including `seq` is on stable storage.
    Synced {
        /// The latest synced persist.
        seq: u64,
    },
    /// The snapshot whose last piece was written did not load: the next
    /// piece may start the transfer again.
    InstallFailed {
        /// The last log index the snapshot covers.
        index: u64,
    },
    /// The host finished writing and loading the snapshot a leader sent:
    /// its registers, as of `index`.
    Installed {
        /// The last log index the snapshot covers.
        index: u64,
        /// The term of that entry.
        term: u64,
        /// The digest of everything applied up to it.
        digest: u64,
        /// The registers.
        kv: Kv,
        /// The configuration as of `index`.
        members: crate::members::Members,
    },
}

/// One write the host makes to stable storage, in order with the others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Persist {
    /// Its number, answered by [`Input::Synced`].
    pub seq: u64,
    /// The hard state, when it changed.
    pub hard: Option<HardState>,
    /// Discard every entry at or after this index first.
    pub truncate_from: Option<u64>,
    /// Then append these.
    pub append: Vec<Entry>,
    /// The log now starts after this index: every entry is dropped and the
    /// next one is `rebase + 1`.
    pub rebase: Option<u64>,
    /// A piece of a snapshot a leader sent, to write to disk.
    pub snapshot: Option<SnapWrite>,
}

/// One piece of an incoming snapshot file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapWrite {
    /// The last log index the snapshot covers.
    pub index: u64,
    /// Where in the file the bytes go (0 starts the file afresh).
    pub offset: u64,
    /// The bytes.
    pub data: Vec<u8>,
    /// Whether this is the last piece: the host then checks the file,
    /// loads it and answers with [`Input::Installed`].
    pub done: bool,
}

/// What the host must do.
#[derive(Debug)]
pub enum Action {
    /// Send a message.
    Send {
        /// The receiver.
        to: NodeId,
        /// The message.
        msg: Msg,
    },
    /// Write to stable storage, then answer with [`Input::Synced`].
    Persist(Persist),
    /// Read the next piece of the durable snapshot covering `index`
    /// starting at `offset`, and send it to `to` as a [`Msg::SnapChunk`]
    /// in `term` with the given `snap_term`.
    ReadSnapshot {
        /// The follower.
        to: NodeId,
        /// The leader's term.
        term: u64,
        /// The snapshot's last log index.
        index: u64,
        /// The term of that entry.
        snap_term: u64,
        /// Where to read.
        offset: u64,
    },
    /// The configuration in effect changed: peers to start or stop.
    Members(crate::members::Members),
    /// This replica applied its own removal: it has stopped, and the host
    /// should stop it and keep its directory.
    Removed,
    /// Answer a client request.
    Respond {
        /// The request's id.
        req: u64,
        /// The answer.
        reply: Reply,
    },
}
