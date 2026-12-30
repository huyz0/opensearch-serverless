//! The caretaker's state handed to a full leader (ADR 0227 decision 1):
//! once it stays the manager of a committed state with no Java node to
//! hand the role to, a Rust node that can lead takes everything a leader
//! goes on with.

use oss_stock_coordination::wire::Join;
use oss_transport::node::DiscoveryNode;

use super::{Caretaker, Mode};
use crate::persisted::PersistedState;
use crate::state::CoordinationState;
use crate::strategy::ElectionStrategy;

/// What a leader takes over from a caretaker.
pub struct Handover<P, S> {
    /// The coordination state, its committed state the last accepted one.
    pub coordination: CoordinationState<P, S>,
    /// The highest term seen, which the next election or abdication
    /// starts above (`maxTermSeen`).
    pub max_term_seen: i64,
    /// This node's last vote.
    pub last_join: Option<Join>,
    /// The cluster-manager-eligible peers discovery found.
    pub discovered: Vec<DiscoveryNode>,
}

impl<P: PersistedState, S: ElectionStrategy> Caretaker<P, S> {
    /// Whether it can hand over: it leads a committed state with no
    /// publication out, no later term seen (which the Java leader stands
    /// again for) and every effect polled.
    ///
    /// The host's own work in flight, a join still in validation or an
    /// armed publication timer, is the host's to settle first. Left
    /// behind: the joiners' votes not in the coordination state (those of
    /// joiners already in the state), the acknowledgements of the last
    /// publication, and the state UUID source, which the leader brings.
    pub fn can_hand_over(&self) -> bool {
        self.mode == Mode::Leader
            && self.published.is_none()
            && self.max_term_seen == self.coordination.current_term()
            && self.effects.is_empty()
    }

    /// Its state, to a full leader, if it [`Self::can_hand_over`];
    /// otherwise itself back.
    ///
    /// # Errors
    ///
    /// The caretaker, unchanged, when it cannot hand over.
    pub fn hand_over(self) -> Result<Handover<P, S>, Box<Self>> {
        if !self.can_hand_over() {
            // ALLOC: one caretaker, given back.
            return Err(Box::new(self));
        }
        Ok(Handover {
            coordination: self.coordination,
            max_term_seen: self.max_term_seen,
            last_join: self.last_join,
            discovered: self.discovered,
        })
    }
}
