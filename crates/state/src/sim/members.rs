//! A member-change driver for the simulation (ADR 0905): from the leader's
//! own view of the configuration it asks for the next step of a rolling
//! replacement: promote a learner, else remove the oldest voter once the
//! group grew past its bootstrap size, else add a learner on a slot that
//! never held an id. A step that is refused or lost is simply asked again.

use super::cluster::{Event, Req, Sim};
use crate::command::{NodeId, Op};
use crate::members::MemberOp;
use crate::raft::Bug;

impl Sim {
    /// Asks for the next member change, if the leader says one is due.
    pub(super) fn member_step(&mut self) {
        // An answer to the last ask settles it; one still out is waited for.
        // Planted faults in the guards only show when the driver does not
        // wait for the last change to settle.
        let eager = matches!(
            self.cfg.raft.bug,
            Bug::TwoInFlight | Bug::NoTermGuard | Bug::PromoteEarly
        );
        if let Some(req) = self.member_req {
            if !eager && self.answers.remove(&req).is_none() && self.now < self.member_until {
                return;
            }
            self.member_req = None;
        }
        let Some(leader) = self.leader() else {
            return;
        };
        let Some(raft) = self
            .nodes
            .get(leader as usize)
            .and_then(|n| n.raft.as_ref())
        else {
            return;
        };
        let members = raft.members();
        let boot = self.cfg.bootstrap_count();
        let op = if let Some(id) = members.learners.iter().next() {
            Some(MemberOp::Promote { id: *id })
        } else if members.voters.len() > boot {
            members
                .voters
                .iter()
                .next()
                .map(|id| MemberOp::Remove { id: *id })
        } else {
            (0..self.cfg.nodes as NodeId)
                .find(|id| !members.ever.contains(id))
                .map(|id| MemberOp::AddLearner {
                    id,
                    node: format!("node-{id}"),
                })
        };
        let Some(op) = op else {
            return;
        };
        let req = self.next_req;
        self.next_req = self.next_req.saturating_add(1);
        self.member_req = Some(req);
        self.member_until = self.now.saturating_add(self.cfg.client_timeout);
        let d = self.client_delay();
        self.schedule(
            d,
            Event::Request {
                node: leader,
                req,
                body: Req::Op(Op::Member(op)),
            },
        );
    }
}
