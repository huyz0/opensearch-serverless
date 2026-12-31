//! What the standing machine answers while it leads, beyond leader
//! checks and what the full leader takes itself.
//!
//! The caretaker takes no join while its own publication is out; once it
//! commits, a full leader takes the joins or a Java node does (ADR 0227).
//! A peers request gets this node as the manager, so a Java node that
//! comes back finds it. A term-moving request older than the term it
//! holds is refused in the Java's words.

use oss_stock_coordination::Follower;
use oss_stock_coordination::actions::{COMMIT_STATE, FOLLOWER_CHECK, START_JOIN};
use oss_stock_coordination::wire::{
    ApplyCommitRequest, FollowerCheckRequest, MAX_MESSAGE_BYTES, PeersResponse, Rejection,
    RejectionKind, StartJoinRequest, decode, encode,
};
use oss_stock_manager::abdication::is_rust_manager;
use oss_stock_manager::caretaker::Mode as Standing;

use super::{Keeper, LeadCall, Out, Purpose, Stand, unreadable};
use crate::profile::stock::applier::StateApplier;

impl Stand {
    /// A peers request while it leads: its `PeerFinder` is inactive and
    /// names it, so a Java node that comes back finds the manager to join.
    pub(super) fn peers_answer(&self) -> Result<Vec<u8>, Rejection> {
        let response = PeersResponse {
            cluster_manager: Some(self.local.clone()),
            known_peers: Vec::new(),
            term: self.term(),
        };
        // ALLOC: one small answer per peers request.
        encode(MAX_MESSAGE_BYTES, |o| response.write(o)).map_err(|e| unreadable(&e))
    }

    /// Whether a request of an action no handler serves gets the answer
    /// a Java sender retries after the next state (`handing_on`): from
    /// winning until this node applied a state of a later term that names
    /// another manager, except while the full leader leads
    /// ([`Stand::unserved`]). A Java node applies that state at about the
    /// same time, so one that still holds the state this node published
    /// retries rather than fails. A halted follower answers nothing.
    pub(crate) fn handing_on(&mut self, follower: &Follower<StateApplier>) -> bool {
        let leading = matches!(
            self.keeper.as_ref().map(Keeper::mode),
            Some(Standing::Leader)
        ) || self.leads();
        if follower.halted().is_some() {
            self.led = None;
        } else if leading {
            self.led = Some(self.term());
        } else if let Some(led) = self.led {
            let moved_on = follower.applier().committed_shared().is_some_and(|state| {
                state.metadata.coordination.term > led
                    && state
                        .nodes
                        .cluster_manager
                        .as_ref()
                        .is_some_and(|manager| *manager != self.local.id)
            });
            if moved_on {
                self.led = None;
            }
        }
        self.led.is_some()
    }

    /// Whether the follower voted for a Java node in a term not seen
    /// yet.
    pub(super) fn voted_for_java(&mut self, follower: &Follower<StateApplier>) -> bool {
        let Some(vote) = follower.last_vote() else {
            return false;
        };
        if vote.term <= self.voted_java || is_rust_manager(&vote.target) {
            return false;
        }
        self.voted_java = vote.term;
        true
    }

    /// Forgets every call in flight, the caretaker's and the leader's,
    /// refusing the joins whose validation is among them: a Java joiner
    /// waits on its join with no timeout.
    pub(super) fn clear_calls(&mut self) {
        for (_, purpose) in self.calls.drain() {
            let Purpose::Lead(LeadCall::Validate { call, .. }) = purpose else {
                continue;
            };
            let request = call.request;
            self.out.push_back(Out::Reply {
                request,
                result: Err(Rejection::coordination(
                    // ALLOC: one message per refused join.
                    "this node no longer leads".to_owned(),
                )),
            });
        }
    }
}

/// A join while the caretaker's own publication is out: it takes none.
/// Once that commits, a full leader takes the joins, or a Java node does.
pub(super) fn refused_while_publishing() -> Rejection {
    Rejection::coordination(
        // ALLOC: one message per refused join.
        "this node takes no joiner until its election state is committed".to_owned(),
    )
}

/// The refusal of a term-moving request older than `current`, in the
/// Java's words, or `None` for one the follower answers. A publication is
/// always the follower's: its term is inside the compressed state.
pub(super) fn stale(action: &str, body: &[u8], current: i64) -> Option<Rejection> {
    let message = match action {
        START_JOIN => {
            let term = decode(body, "a start-join", StartJoinRequest::read)
                .ok()?
                .term;
            (term <= current)
                .then(|| format!("incoming term {term} not greater than current term {current}"))
        }
        COMMIT_STATE => {
            let term = decode(body, "a commit", ApplyCommitRequest::read)
                .ok()?
                .term;
            (term < current)
                .then(|| format!("incoming term {term} does not match current term {current}"))
        }
        FOLLOWER_CHECK => {
            let term = decode(body, "a follower check", FollowerCheckRequest::read)
                .ok()?
                .term;
            (term < current).then(|| {
                format!(
                    "onFollowerCheckRequest: current term is {current} but follower check request has term {term}"
                )
            })
        }
        _ => None,
    }?;
    Some(Rejection {
        kind: RejectionKind::CoordinationState,
        // ALLOC: one message per refused request.
        message,
    })
}
