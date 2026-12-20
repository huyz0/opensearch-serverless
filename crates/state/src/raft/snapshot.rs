//! Snapshots: the host writes the registers to a file at an applied
//! index and the core drops the log it covers; a follower behind that
//! log is sent the file in pieces.

use super::{Raft, Role, inc};
use crate::command::NodeId;
use crate::kv::Kv;
use crate::members::Members;
use crate::raft::types::{Action, Bug, Msg, SnapWrite};

/// Heartbeats without an answer before a piece is sent again.
const SNAP_RESEND: u32 = 5;

impl Raft {
    /// The point a snapshot would cover now: the applied index, the term
    /// of that entry, the digest of everything applied and the
    /// configuration as of that index (never an uncommitted change above
    /// it).
    pub fn snapshot_point(&self) -> (u64, u64, u64, Members) {
        let term = self.term_at(self.applied).unwrap_or(self.snap_term);
        (
            self.applied,
            term,
            self.digest,
            self.members_at(self.applied),
        )
    }

    /// Drops the log up to `index` after the host made a snapshot of the
    /// registers at `index` durable. `index` must be applied.
    pub fn compact(&mut self, index: u64) {
        if index <= self.snap_index || index > self.applied {
            return;
        }
        let Some(term) = self.term_at(index) else {
            return;
        };
        // The base takes the member entries the log is about to lose.
        self.base = self.members_at(index);
        self.cfg_at.retain(|i| *i > index);
        let drop = usize::try_from(index.saturating_sub(self.snap_index)).unwrap_or(usize::MAX);
        self.log.drain(..drop.min(self.log.len()));
        self.snap_index = index;
        self.snap_term = term;
        self.snap_out.clear();
        // Entries applied after `index` (while a snapshot was written in the
        // background) are still in the log and still count.
        let after = self.log.iter().take_while(|e| e.index <= self.applied);
        self.applied_bytes = after.fold(0, |n, e| {
            n.saturating_add(u64::try_from(e.op.bytes()).unwrap_or(u64::MAX))
        });
    }

    /// Whether `bug` is planted (only in tests and the simulation).
    #[must_use]
    pub fn planted(&self, bug: super::Bug) -> bool {
        self.cfg.bug(bug)
    }

    /// Bytes of the entries applied since the log was last cut: what a
    /// snapshot now would let the log drop.
    #[must_use]
    pub fn applied_bytes(&self) -> u64 {
        self.applied_bytes
    }

    /// Whether a follower that acknowledged a piece within the last two
    /// election windows is being sent the snapshot: taking a new one now
    /// would restart that transfer. A follower gone quiet holds nothing.
    #[must_use]
    pub fn sending_snapshot(&self) -> bool {
        self.snap_out.values().any(|(_, quiet)| *quiet < 2)
    }

    /// An election window passed: each follower being sent the snapshot
    /// has been quiet one more.
    pub(super) fn age_snapshot_sends(&mut self) {
        for (_, quiet) in self.snap_out.values_mut() {
            *quiet = quiet.saturating_add(1);
        }
    }

    /// Starts from a snapshot the host loaded: the registers at `index`.
    /// The log given to `new` must start at `index + 1`.
    #[must_use]
    pub fn restore(mut self, index: u64, term: u64, digest: u64, kv: Kv, members: Members) -> Self {
        self.base = members;
        self.cfg_at.retain(|i| *i > index);
        // A snapshot covers entries of its term, so the replica has seen
        // that term. A restored group is seeded at a term above anything
        // the lost cluster reached: starting below it, the first leader
        // would append entries of a lower term after the snapshot's, and a
        // surviving old voter would count as more up to date.
        if term > self.term && !self.cfg.bug(Bug::TermBelowSnapshot) {
            self.term = term;
            self.vote = None;
        }
        self.snap_index = index;
        self.snap_term = term;
        self.commit = index;
        self.applied = index;
        self.applied_bytes = 0;
        self.digest = digest;
        self.kv = kv;
        self.feed = super::feed::Feed::starting_at(index);
        self.stable = self.last_index();
        self.recompute_members();
        self.out.clear();
        self
    }

    /// A heartbeat's turn to send a piece: only when none is awaiting an
    /// answer, or one was lost (no answer for a few heartbeats).
    pub(super) fn resend_snapshot(&mut self, peer: NodeId) {
        let waited = self.snap_wait.entry(peer).or_insert(u32::MAX);
        if *waited < SNAP_RESEND {
            *waited = waited.saturating_add(1);
            return;
        }
        self.send_snapshot(peer);
    }

    /// Asks the follower for the next piece of the snapshot, or starts
    /// one: called when its next index is inside what the snapshot covers.
    pub(super) fn send_snapshot(&mut self, peer: NodeId) {
        self.snap_wait.insert(peer, 0);
        let offset = self.snap_out.entry(peer).or_insert((0, 0)).0;
        let (term, index, snap_term) = (self.term, self.snap_index, self.snap_term);
        self.out.push(Action::ReadSnapshot {
            to: peer,
            term,
            index,
            snap_term,
            offset,
        });
    }

    pub(super) fn on_snap_ack(&mut self, from: NodeId, index: u64, offset: u64, done: bool) {
        if self.role != Role::Leader || index != self.snap_index {
            return;
        }
        self.active.insert(from);
        if let Some(sent) = self.snap_out.get_mut(&from) {
            sent.1 = 0;
        }
        if done {
            self.snap_out.remove(&from);
            self.snap_wait.remove(&from);
            let matched = self.matched.entry(from).or_insert(0);
            *matched = (*matched).max(index);
            let m = *matched;
            let next = self.next.entry(from).or_insert(1);
            *next = (*next).max(inc(m));
            self.maybe_commit();
            self.send_append(from);
        } else {
            // A repeated or late answer must not start a second chain of
            // pieces; only a restart from 0 may go back.
            let at = self.snap_out.get(&from).map_or(0, |s| s.0);
            if offset == at && self.snap_wait.get(&from).is_some_and(|w| *w < SNAP_RESEND)
                || (offset < at && offset != 0)
            {
                return;
            }
            self.snap_out.insert(from, (offset, 0));
            self.send_snapshot(from);
        }
    }

    pub(super) fn on_snap_chunk(
        &mut self,
        from: NodeId,
        index: u64,
        snap_term: u64,
        offset: u64,
        data: Vec<u8>,
        done: bool,
    ) {
        if self.role == Role::Leader {
            return;
        }
        if self.role != Role::Follower {
            self.become_follower(self.term, Some(from));
        }
        self.leader = Some(from);
        self.elapsed = 0;
        self.soon = None;
        self.retry = false;
        let term = self.term;
        if self.installing == Some(index) && offset > 0 {
            // Loading the file: a late copy of a piece changes nothing.
            return;
        }
        if index <= self.applied {
            // Already applied past it: the follower's log matches up to there.
            self.send_gated(
                from,
                Msg::SnapAck {
                    term,
                    index,
                    offset: 0,
                    done: true,
                },
            );
            return;
        }
        let wanted = match self.incoming {
            Some((i, next)) if i == index => next,
            _ => 0,
        };
        if offset != wanted {
            self.send_gated(
                from,
                Msg::SnapAck {
                    term,
                    index,
                    offset: wanted,
                    done: false,
                },
            );
            return;
        }
        let end = offset.saturating_add(u64::try_from(data.len()).unwrap_or(0));
        self.incoming = if done { None } else { Some((index, end)) };
        self.installing = done.then_some(index);
        let _ = snap_term;
        self.persist_with(
            false,
            None,
            Vec::new(),
            None,
            Some(SnapWrite {
                index,
                offset,
                data,
                done,
            }),
        );
        if !done {
            self.send_gated(
                from,
                Msg::SnapAck {
                    term,
                    index,
                    offset: end,
                    done: false,
                },
            );
        }
    }

    /// The host loaded the snapshot whose last piece was written.
    pub(super) fn installed(
        &mut self,
        index: u64,
        term: u64,
        digest: u64,
        kv: Kv,
        members: Members,
    ) {
        self.installing = None;
        let leader = self.leader;
        if index > self.applied {
            let keep = index <= self.last_index() && self.term_at(index) == Some(term);
            if keep {
                let drop =
                    usize::try_from(index.saturating_sub(self.snap_index)).unwrap_or(usize::MAX);
                self.log.drain(..drop.min(self.log.len()));
                self.stable = self.stable.max(index);
                self.persist_with(false, None, Vec::new(), None, None);
            } else {
                self.log.clear();
                self.persist_with(false, None, Vec::new(), Some(index), None);
                self.stable = index;
            }
            self.snap_index = index;
            self.snap_term = term;
            self.base = members;
            if keep {
                self.cfg_at.retain(|i| *i > index);
            } else {
                self.cfg_at.clear();
            }
            self.recompute_members();
            self.kv = kv;
            self.feed = super::feed::Feed::starting_at(index);
            self.digest = digest;
            self.applied = index;
            self.applied_bytes = 0;
            self.commit = self.commit.max(index);
            self.commit_to(self.commit);
            self.retire_if_removed_in_config();
        }
        if let Some(to) = leader {
            let t = self.term;
            self.send_gated(
                to,
                Msg::SnapAck {
                    term: t,
                    index,
                    offset: 0,
                    done: true,
                },
            );
        }
    }
}

#[cfg(test)]
#[path = "restore_term_tests.rs"]
mod restore_term_tests;
