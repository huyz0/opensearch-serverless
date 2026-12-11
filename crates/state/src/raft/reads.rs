//! Client requests on the leader: proposals, and reads by ReadIndex.

use super::{Raft, Read, Role, inc};
use crate::command::{Op, Query, Reply};
use crate::kv::Kv;
use crate::raft::types::Bug;

impl Raft {
    pub(super) fn propose(&mut self, req: u64, op: Op) {
        if self.role != Role::Leader {
            let hint = self.leader;
            self.respond(req, Reply::NotLeader(hint));
            return;
        }
        if let Err(why) = Kv::check(&op) {
            self.respond(req, Reply::Refused(why));
            return;
        }
        if let Op::Member(member) = &op
            && self.propose_member(req, op.clone(), &member.clone())
        {
            return;
        }
        if let Op::Range(crate::range::RangeOp::Split { replicas, .. }) = &op
            && let Err(why) = self.check_split(replicas)
        {
            self.respond(req, Reply::Refused(why));
            return;
        }
        let bytes = op.bytes();
        if self.uncommitted.saturating_add(bytes) > self.cfg.max_uncommitted_bytes {
            self.respond(req, Reply::Busy);
            return;
        }
        let index = self.append_op(op);
        self.waiting.insert(index, (req, bytes));
        self.uncommitted = self.uncommitted.saturating_add(bytes);
        self.broadcast_append();
        self.maybe_commit();
    }

    pub(super) fn read(&mut self, req: u64, query: Query) {
        if self.role != Role::Leader {
            let hint = self.leader;
            self.respond(req, Reply::NotLeader(hint));
            return;
        }
        if self.reads.len().saturating_add(self.parked.len()) >= self.cfg.max_pending_reads {
            self.respond(req, Reply::Busy);
            return;
        }
        if self.commit < self.start {
            // Nothing of this term is committed yet: the commit index may
            // be behind what an earlier leader acknowledged.
            self.parked.push((req, query));
            return;
        }
        self.start_read(req, query);
    }

    pub(super) fn release_parked(&mut self) {
        if self.commit < self.start {
            return;
        }
        for (req, query) in std::mem::take(&mut self.parked) {
            self.start_read(req, query);
        }
    }

    fn start_read(&mut self, req: u64, query: Query) {
        self.ctx = inc(self.ctx);
        self.reads.push(Read {
            ctx: self.ctx,
            index: self.commit,
            req,
            query,
        });
        self.broadcast_append();
        self.confirm_reads();
    }

    /// Answers each read whose round a quorum acknowledged and whose
    /// commit index is applied.
    pub(super) fn confirm_reads(&mut self) {
        if self.role != Role::Leader {
            return;
        }
        let quorum = self.quorum();
        let reads = std::mem::take(&mut self.reads);
        for read in reads {
            let counted = self.counted();
            let acks = counted
                .iter()
                .filter(|v| **v != self.id && self.acked.get(v).is_some_and(|c| *c >= read.ctx))
                .count()
                .saturating_add(usize::from(counted.contains(&self.id)));
            let sure = acks >= quorum || self.cfg.bug(Bug::ReadWithoutQuorum);
            if sure && self.applied >= read.index {
                let reply = self.answer(&read.query);
                self.respond(read.req, reply);
            } else {
                self.reads.push(read);
            }
        }
    }
}
