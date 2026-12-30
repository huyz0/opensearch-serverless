//! What a publication round asks of the coordination state, and what it
//! asks of its host.

use oss_stock_coordination::wire::{ApplyCommitRequest, Join, PublishResponse};
use oss_stock_manager::{CoordinationState, ElectionStrategy, PersistedState, VoteCollection};
use oss_transport::node::DiscoveryNode;

/// The coordination state as a publication uses it.
pub trait Coordination {
    /// `CoordinationState.handlePublishResponse`: the commit, once `source`'s
    /// acceptance makes a publish quorum.
    ///
    /// # Errors
    ///
    /// The rejection's message.
    fn handle_publish_response(
        &mut self,
        source: &DiscoveryNode,
        response: PublishResponse,
    ) -> Result<Option<ApplyCommitRequest>, String>;

    /// `CoordinationState.isPublishQuorum`.
    fn is_publish_quorum(&self, votes: &VoteCollection) -> bool;
}

impl<P: PersistedState, S: ElectionStrategy> Coordination for CoordinationState<P, S> {
    fn handle_publish_response(
        &mut self,
        source: &DiscoveryNode,
        response: PublishResponse,
    ) -> Result<Option<ApplyCommitRequest>, String> {
        CoordinationState::handle_publish_response(self, source, response)
            .map_err(|e| e.to_string())
    }

    fn is_publish_quorum(&self, votes: &VoteCollection) -> bool {
        CoordinationState::is_publish_quorum(self, votes)
    }
}

/// What a node is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// The whole state.
    Full,
    /// A diff on the previous state.
    Diff,
}

/// Why sending the state to a node failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendFailure {
    /// The node could not apply the diff
    /// (`IncompatibleClusterStateVersionException`).
    Incompatible(String),
    /// Any other failure: the node is out of the round.
    Other(String),
}

/// One thing for the host to do or hear, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Send the state to a node.
    Publish {
        /// The addressee.
        to: DiscoveryNode,
        /// Whole or a diff.
        form: Form,
    },
    /// Send the commit to a node.
    Commit {
        /// The addressee.
        to: DiscoveryNode,
        /// The commit.
        commit: Box<ApplyCommitRequest>,
    },
    /// A publish quorum accepted (`AckListener.onCommit`).
    Committed {
        /// Milliseconds since the round started.
        elapsed_ms: u64,
    },
    /// A node other than the local one applied the state or dropped out
    /// (`AckListener.onNodeAck`); on success the lag detector learns its
    /// applied version.
    NodeAck {
        /// The node.
        node: DiscoveryNode,
        /// Why it dropped out, if it did.
        error: Option<String>,
    },
    /// A node accepted without a vote for this manager
    /// (`onMissingJoin`): if its vote is missing the host raises the
    /// highest term seen to the next term, so a later election goes past it.
    MissingJoin(DiscoveryNode),
    /// A vote that came with an acceptance after the round finished
    /// successfully, for the host to handle at once
    /// (`handleAssociatedJoin`: only if it is in the current term and the
    /// vote is still missing).
    Join(Box<Join>),
    /// The round is over for the local node. Nodes still in the round may
    /// answer later: the host keeps feeding their answers until
    /// [`Publication::incomplete`](super::Publication::incomplete) is
    /// empty, and `Commit`, `NodeAck`, `MissingJoin` and `Join` can follow.
    Finished(Finished),
}

/// How a round ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    /// Applied by the local node after a commit, or why not; the host
    /// applies the state only on success, else it becomes a candidate and
    /// fails the batch with `FailedToCommitClusterStateException`.
    ///
    /// The nodes that applied it are read after the host applied the state
    /// ([`Publication::completed_nodes`](super::Publication::completed_nodes)),
    /// as the abdication check does: more may have applied meanwhile.
    pub result: Result<(), String>,
    /// On success, the votes that came with acceptances, for the host to
    /// handle once it applied the state (`handleAssociatedJoin`); empty on
    /// failure, when the host becomes a candidate.
    pub joins: Vec<Join>,
}
