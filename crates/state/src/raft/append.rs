//! Replication: a follower taking entries, a leader sending them,
//! committing and applying.

use super::{Raft, Role, inc};
use crate::command::{NodeId, Op};
use crate::raft::types::{Bug, Entry, Msg};

impl Raft {
    pub(super) fn on_append(
        &mut self,
        from: NodeId,
        prev_index: u64,
        prev_term: u64,
        entries: Vec<Entry>,
        leader_commit: u64,
        ctx: u64,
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
        if self.heard.0 != term || self.heard.1 < ctx {
            self.heard = (term, ctx);
        }
        let covered = prev_index < self.snap_index;
        if prev_index > self.last_index()
            || (!covered && self.term_at(prev_index) != Some(prev_term))
        {
            let mut hint = prev_index.saturating_sub(1).min(self.last_index());
            while hint > 0 && self.term_at(hint).is_some_and(|t| t > prev_term) {
                hint = hint.saturating_sub(1);
            }
            self.send_gated(
                from,
                Msg::AppendReply {
                    term,
                    success: false,
                    index: hint,
                    ctx,
                },
            );
            return;
        }
        // A committed entry never changes: a leader that says otherwise is
        // not one. Checked before anything is taken from the batch.
        if entries.iter().any(|e| {
            e.index > self.snap_index
                && e.index <= self.commit
                && self.term_at(e.index) != Some(e.term)
        }) {
            return;
        }
        let matching = prev_index.saturating_add(u64::try_from(entries.len()).unwrap_or(0));
        let mut fresh = Vec::new();
        let mut truncate_from = None;
        let mut added = Vec::new();
        for entry in entries {
            if entry.index <= self.snap_index {
                continue;
            }
            if truncate_from.is_none() && entry.index <= self.last_index() {
                if self.term_at(entry.index) == Some(entry.term) {
                    continue;
                }
                if self.cfg.bug(Bug::KeepConflicting) {
                    continue;
                }
                truncate_from = Some(entry.index);
                let keep = usize::try_from(
                    entry
                        .index
                        .saturating_sub(self.snap_index.saturating_add(1)),
                )
                .unwrap_or(0);
                self.log.truncate(keep);
                self.cut_member_entries(entry.index);
            }
            if matches!(entry.op, Op::Member(_)) {
                added.push(entry.index);
            }
            self.log.push(entry.clone());
            fresh.push(entry);
        }
        self.note_member_entries(added);
        if truncate_from.is_some() || !fresh.is_empty() {
            self.persist(false, truncate_from, fresh);
        }
        self.send_gated(
            from,
            Msg::AppendReply {
                term,
                success: true,
                index: matching,
                ctx,
            },
        );
        self.commit_to(leader_commit.min(matching));
    }

    pub(super) fn on_append_reply(&mut self, from: NodeId, success: bool, index: u64, ctx: u64) {
        if self.role != Role::Leader {
            return;
        }
        self.active.insert(from);
        let acked = self.acked.entry(from).or_insert(0);
        *acked = (*acked).max(ctx);
        let matched = *self.matched.get(&from).unwrap_or(&0);
        let next = *self.next.get(&from).unwrap_or(&1);
        if success {
            let matched = matched.max(index);
            self.matched.insert(from, matched);
            self.next.insert(from, next.max(inc(matched)));
            self.maybe_commit();
            // A removed replica that has the removal and the commit that
            // covers it has been told: one last append, then it is left.
            if let Some((at, _)) = self.farewell.get(&from).copied()
                && matched >= at
                && self.commit >= at
            {
                // From what it holds, not from what is in flight to it: a
                // refusal of this last append would not be heard.
                self.next.insert(from, inc(matched));
                self.send_append(from);
                self.farewell.remove(&from);
                return;
            }
            if self
                .next
                .get(&from)
                .is_some_and(|n| *n <= self.last_index())
            {
                self.send_append(from);
            }
        } else {
            let back = inc(index).min(next).max(inc(matched)).max(1);
            self.next.insert(from, back);
            self.send_append(from);
        }
        self.confirm_reads();
    }

    pub(super) fn broadcast_append(&mut self) {
        for peer in self.peers() {
            self.send_append(peer);
        }
    }

    pub(super) fn send_append(&mut self, peer: NodeId) {
        let next = *self.next.get(&peer).unwrap_or(&1);
        if next <= self.snap_index {
            self.resend_snapshot(peer);
            return;
        }
        let prev_index = next.saturating_sub(1);
        let prev_term = self.term_at(prev_index).unwrap_or(0);
        let from =
            usize::try_from(prev_index.saturating_sub(self.snap_index)).unwrap_or(usize::MAX);
        let mut entries = Vec::new();
        let mut bytes = 0usize;
        for e in self.log.iter().skip(from) {
            let size = e.op.bytes();
            if !entries.is_empty()
                && (entries.len() >= self.cfg.max_batch_entries
                    || bytes.saturating_add(size) > self.cfg.max_batch_bytes)
            {
                break;
            }
            bytes = bytes.saturating_add(size);
            // ALLOC: bounded by max_batch_entries and max_batch_bytes.
            entries.push(e.clone());
        }
        // What is sent is in flight: the next append starts after it, so
        // an answer to an older one does not send it again. A lost append
        // shows as a gap the follower refuses, and the refusal moves `next`
        // back.
        if let Some(last) = entries.last() {
            self.next.insert(peer, inc(last.index));
        }
        let (term, commit, ctx) = (self.term, self.commit, self.ctx);
        self.send(
            peer,
            Msg::Append {
                term,
                prev_index,
                prev_term,
                entries,
                commit,
                ctx,
            },
        );
    }

    /// Commits what a quorum of synced logs holds, in this term.
    pub(super) fn maybe_commit(&mut self) {
        if self.role != Role::Leader {
            return;
        }
        let mut matches: Vec<u64> = self
            .counted()
            .iter()
            .map(|v| {
                if *v == self.id {
                    self.stable
                } else {
                    self.matched.get(v).copied().unwrap_or(0)
                }
            })
            .collect();
        matches.sort_unstable_by(|a, b| b.cmp(a));
        let Some(&q) = matches.get(self.quorum().saturating_sub(1)) else {
            return;
        };
        if q > self.commit
            && (self.term_at(q) == Some(self.term) || self.cfg.bug(Bug::CommitOldTerm))
        {
            if self.voters_only_quorum_point() < q {
                self.breaches = self.breaches.saturating_add(1);
            }
            self.commit_to(q);
            self.broadcast_append();
        }
    }

    pub(super) fn commit_to(&mut self, commit: u64) {
        let commit = commit.min(self.last_index());
        if commit <= self.commit {
            return;
        }
        self.commit = commit;
        while self.applied < self.commit {
            self.applied = inc(self.applied);
            let Some(entry) = self.entry(self.applied).cloned() else {
                break;
            };
            self.digest = (self.digest ^ entry.op.fingerprint() ^ entry.term.rotate_left(17))
                .wrapping_mul(0x0100_0000_01b3)
                ^ entry.index;
            let reply = self.kv.apply_at(&entry.op, entry.index);
            let size = u64::try_from(entry.op.bytes()).unwrap_or(u64::MAX);
            self.applied_bytes = self.applied_bytes.saturating_add(size);
            let removal = matches!(entry.op, Op::Member(_)).then(|| entry.op.clone());
            self.feed.note(
                entry.index,
                &entry.op,
                &reply,
                (self.cfg.feed_events, self.cfg.feed_bytes),
            );
            if let Some((req, bytes)) = self.waiting.remove(&entry.index) {
                self.uncommitted = self.uncommitted.saturating_sub(bytes);
                self.respond(req, reply);
            }
            if let Some(op) = removal {
                self.retire_if_removed(&op);
                if self.retired {
                    return;
                }
            }
        }
        if self.role == Role::Leader {
            self.release_parked();
            self.confirm_reads();
        }
    }
}
