//! One node a publication goes to, and where its round stands
//! (`Publication.PublicationTarget`).

use oss_transport::node::DiscoveryNode;

/// `PublicationTargetState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    /// Nothing sent yet.
    NotStarted,
    /// Out of the round: failed, faulty or cancelled.
    Failed,
    /// The state was sent; no answer yet.
    SentPublishRequest,
    /// The node accepted; the commit waits for a quorum.
    WaitingForQuorum,
    /// The commit was sent; no answer yet.
    SentApplyCommit,
    /// The node applied the commit.
    AppliedCommit,
}

impl TargetState {
    /// The Java's name for the state, as a log line shows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::NotStarted => "NOT_STARTED",
            Self::Failed => "FAILED",
            Self::SentPublishRequest => "SENT_PUBLISH_REQUEST",
            Self::WaitingForQuorum => "WAITING_FOR_QUORUM",
            Self::SentApplyCommit => "SENT_APPLY_COMMIT",
            Self::AppliedCommit => "APPLIED_COMMIT",
        }
    }
}

/// A node and its state in the round.
#[derive(Debug, Clone)]
pub(super) struct Target {
    pub(super) node: DiscoveryNode,
    pub(super) state: TargetState,
    pub(super) ack_pending: bool,
    /// Whether the last state sent was a diff, so a refusal of it as
    /// incompatible is answered with the whole state.
    pub(super) sent_diff: bool,
}

impl Target {
    pub(super) fn new(node: DiscoveryNode) -> Self {
        Self {
            node,
            state: TargetState::NotStarted,
            ack_pending: true,
            sent_diff: false,
        }
    }

    /// `isActive`: neither failed nor applied.
    pub(super) fn is_active(&self) -> bool {
        !matches!(self.state, TargetState::Failed | TargetState::AppliedCommit)
    }

    /// `mayCommitInFuture`: it can still accept.
    pub(super) fn may_commit_in_future(&self) -> bool {
        matches!(
            self.state,
            TargetState::NotStarted
                | TargetState::SentPublishRequest
                | TargetState::WaitingForQuorum
        )
    }

    /// Whether `node` is this target: the same process, as the Java's
    /// `DiscoveryNode.equals` compares ephemeral ids.
    pub(super) fn is(&self, node: &DiscoveryNode) -> bool {
        self.node.ephemeral_id == node.ephemeral_id
    }

    /// `ackOnce`: whether the ack is still owed, which this call settles.
    pub(super) fn take_ack(&mut self) -> bool {
        std::mem::replace(&mut self.ack_pending, false)
    }
}
