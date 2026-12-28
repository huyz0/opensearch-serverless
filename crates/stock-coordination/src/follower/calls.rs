//! The answers to the follower's own calls: peers requests, joins and
//! leader checks.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use super::outbox::Purpose;
use super::{CallFailure, CallId, Follower, MAX_PENDING_JOINS, Mode, is_cluster_manager_eligible};
use crate::actions::JOIN;
use crate::applier::Applier;
use crate::settings::Millis;
use crate::wire::{Join, JoinRequest, PeersResponse, decode};

impl<A: Applier> Follower<A> {
    /// A call's answer: the response's bytes, or why it failed. An answer
    /// to a call already timed out is ignored.
    pub fn answered(&mut self, now: Millis, call: CallId, result: Result<&[u8], CallFailure>) {
        self.now = self.now.max(now);
        if self.halted.is_some() {
            return;
        }
        let Some(purpose) = self.out.answered(call) else {
            return;
        };
        match result {
            Ok(body) => self.call_succeeded(purpose, body),
            Err(failure) => self.call_failed(purpose, failure),
        }
    }

    fn call_succeeded(&mut self, purpose: Purpose, body: &[u8]) {
        match purpose {
            Purpose::Peers(address) => {
                let response = decode(body, "a peers response", PeersResponse::read).ok();
                let found = self.peers.answered(&address, response, &mut self.out);
                if let Some((manager, term)) = found {
                    self.on_active_manager_found(&manager, term);
                }
            }
            Purpose::Join(key) => {
                self.pending_joins.remove(&key);
            }
            Purpose::LeaderCheck(generation) => {
                let verdict = self.checker.answered(
                    generation,
                    Ok(()),
                    &self.settings.leader_check,
                    self.now,
                );
                self.on_verdict(verdict);
            }
        }
    }

    pub(super) fn call_failed(&mut self, purpose: Purpose, failure: CallFailure) {
        match purpose {
            Purpose::Peers(address) => {
                self.peers.answered(&address, None, &mut self.out);
            }
            Purpose::Join(key) => {
                // The next peer-finder round asks the manager again.
                self.pending_joins.remove(&key);
            }
            Purpose::LeaderCheck(generation) => {
                let verdict = self.checker.answered(
                    generation,
                    Err(failure),
                    &self.settings.leader_check,
                    self.now,
                );
                self.on_verdict(verdict);
            }
        }
    }

    /// `onActiveClusterManagerFound`: join the manager, with this node's
    /// vote when it has one for it in its term.
    fn on_active_manager_found(&mut self, manager: &DiscoveryNode, term: i64) {
        if self.mode != Some(Mode::Candidate) || self.suspended {
            return;
        }
        if self.ensure_term_at_least(manager, term).is_err() {
            return;
        }
        let join = self.join_for(manager, term);
        let current = self.state.current_term();
        self.send_join(manager, current, join);
    }

    /// `sendJoinRequest`, once per destination and request while one is in
    /// flight. A join waits for the manager's answer with no deadline, as
    /// the Java's does: the manager answers once it has published a state
    /// naming this node.
    pub(super) fn send_join(&mut self, destination: &DiscoveryNode, term: i64, join: Option<Join>) {
        if !is_cluster_manager_eligible(destination) {
            return;
        }
        let request = JoinRequest {
            parent: TaskId::EMPTY,
            source: self.local.clone(),
            minimum_term: term,
            join,
        };
        let duplicate = self.pending_joins.values().any(|(to, pending)| {
            *to == destination.ephemeral_id
                && pending.minimum_term == request.minimum_term
                && pending.join == request.join
        });
        if duplicate || self.pending_joins.len() >= MAX_PENDING_JOINS {
            return;
        }
        let key = self.next_join;
        self.next_join = self.next_join.wrapping_add(1);
        let sent = self
            .out
            .call(destination, JOIN, Purpose::Join(key), None, |out| {
                request.write(out)
            });
        if sent.is_some() {
            self.pending_joins
                .insert(key, (destination.ephemeral_id.clone(), request));
        }
    }
}
