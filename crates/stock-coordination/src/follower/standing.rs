//! A cluster-manager-eligible node standing for election: the host hands
//! the durable term to its standing state machine (`oss-stock-manager`'s
//! caretaker) and back. Meanwhile the follower only discovers: it moves
//! no term, joins no manager found, and refuses the requests that would
//! move its term, which the host routes to whoever holds the term.

use oss_transport::node::DiscoveryNode;

use super::{Follower, Mode};
use crate::actions::{COMMIT_STATE, FOLLOWER_CHECK, PUBLISH_STATE, REQUEST_PRE_VOTE, START_JOIN};
use crate::applier::Applier;
use crate::state::{Accepted, CoordinationState};
use crate::wire::{Join, Rejection, RejectionKind};

/// The requests that read or move the term, never answered by a
/// suspended follower.
pub(super) const MOVES_TERM: [&str; 5] = [
    START_JOIN,
    PUBLISH_STATE,
    COMMIT_STATE,
    FOLLOWER_CHECK,
    REQUEST_PRE_VOTE,
];

impl<A: Applier> Follower<A> {
    /// The peers discovery found, manager-eligible or not, each once.
    pub fn found_peers(&self) -> Vec<DiscoveryNode> {
        self.peers.found()
    }

    /// Hands the term away: until [`Follower::resume`] the follower
    /// discovers peers and answers what does not touch the term, and
    /// nothing else. Only a candidate stands.
    pub fn suspend(&mut self) {
        self.suspended = self.mode == Some(Mode::Candidate) && self.halted.is_none();
    }

    /// Its last vote: the node it last joined, in that term.
    pub fn last_vote(&self) -> Option<&Join> {
        self.last_join.as_ref()
    }

    /// Whether the term is handed away.
    pub fn suspended(&self) -> bool {
        self.suspended
    }

    /// Takes the term back as the standing machine left it on disk: its
    /// `term`, its last `accepted` state and its last vote, which a
    /// publish answer to that vote's target carries again. The follower is
    /// a candidate.
    pub fn resume(&mut self, term: i64, accepted: Accepted, last_join: Option<Join>) {
        self.state = CoordinationState::restored(term, accepted);
        // A publish answer carries the vote only in the vote's own term;
        // with no vote cast while standing, the follower's own stays.
        if last_join.is_some() {
            self.last_join = last_join;
        }
        self.suspended = false;
    }

    /// The standing machine's durable write failed: the follower halts as
    /// on its own failed write ([`super::Effect::Halted`]).
    pub fn halt_with(&mut self, reason: String) {
        self.suspended = false;
        let _ = self.halt(Rejection {
            kind: RejectionKind::IllegalState,
            message: reason,
        });
    }
}
