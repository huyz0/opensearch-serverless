//! The leader's checks of the nodes it leads: the followers checker and
//! the lag detector (`Coordinator`'s `followersChecker` and
//! `lagDetector`), each failed or lagging node removed (`removeNode`).

use oss_stock_cluster_state::nodes::DiscoveryNodes;
use oss_stock_manager::{ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;

use super::{Effect, Leader, Life};
use crate::followers::{CheckAnswer, CheckId, CheckStep};

/// `LagDetector.NODE_LEFT_REASON_LAGGING`.
pub const LAGGING: &str = "lagging";

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// A follower check sent for [`Effect::FollowerCheck`] ended, answered
    /// or not (a time-out is [`CheckAnswer::Failed`]); exactly one call per
    /// check.
    pub fn follower_check_answered(&mut self, id: CheckId, answer: CheckAnswer, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        let steps = self.followers.answered(id, answer, now_ms);
        self.check_steps(steps, now_ms);
        self.drive(now_ms);
    }

    /// The connection to `node` dropped: it fails its check at once.
    pub fn disconnected(&mut self, node: &DiscoveryNode, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        let steps = self.followers.disconnected(node);
        self.check_steps(steps, now_ms);
        self.drive(now_ms);
    }

    /// A publication's nodes (`publish`): the checkers and the lag
    /// detector follow them; the nodes failed so far, which the
    /// publication leaves out.
    pub(super) fn publishing_to(
        &mut self,
        nodes: &DiscoveryNodes,
        now_ms: u64,
    ) -> Vec<DiscoveryNode> {
        let steps = self.followers.set_nodes(nodes, &self.local.id);
        self.check_steps(steps, now_ms);
        self.lag.set_tracked(nodes, &self.local.id);
        // ALLOC: the failed nodes still in the state.
        self.followers.faulty().to_vec()
    }

    /// The checks due and the nodes found lagging at `now_ms`.
    pub(super) fn wake_checks(&mut self, now_ms: u64) {
        let steps = self.followers.wake(now_ms);
        self.check_steps(steps, now_ms);
        for lagging in self.lag.wake(now_ms) {
            self.node_failed(lagging.node, LAGGING, now_ms);
        }
    }

    /// When the checks next need [`Self::wake_checks`].
    pub(super) fn next_check_ms(&self) -> Option<u64> {
        [self.followers.next_wake_ms(), self.lag.next_wake_ms()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Checks to send become effects; failed nodes are removed.
    pub(super) fn check_steps(&mut self, steps: Vec<CheckStep>, now_ms: u64) {
        for step in steps {
            match step {
                CheckStep::Send { id, to } => self.effects.push_back(Effect::FollowerCheck {
                    id,
                    to,
                    term: self.coordination.current_term(),
                    timeout_ms: self.followers.timeout_ms(),
                }),
                CheckStep::Failed { node, reason } => self.node_failed(*node, reason, now_ms),
            }
        }
    }

    /// `removeNode`, from inside the leader: held, then queued while there
    /// is room; the caller drives.
    fn node_failed(&mut self, node: DiscoveryNode, reason: &str, now_ms: u64) {
        // ALLOC: the removal's reason, kept with its task.
        self.owe_removal(node, reason.to_owned());
        self.submit_owed(now_ms);
    }
}
