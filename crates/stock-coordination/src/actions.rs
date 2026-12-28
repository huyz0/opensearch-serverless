//! The transport action names of 3.10.0's coordination, as the Java
//! registers them.

/// `PeerFinder.REQUEST_PEERS_ACTION_NAME`.
pub const REQUEST_PEERS: &str = "internal:discovery/request_peers";
/// `JoinHelper.JOIN_ACTION_NAME`.
pub const JOIN: &str = "internal:cluster/coordination/join";
/// `JoinHelper.VALIDATE_JOIN_ACTION_NAME`: a whole state, uncompressed,
/// from a manager before 2.9.0.
pub const VALIDATE_JOIN: &str = "internal:cluster/coordination/join/validate";
/// `JoinHelper.VALIDATE_COMPRESSED_JOIN_ACTION_NAME`.
pub const VALIDATE_COMPRESSED_JOIN: &str = "internal:cluster/coordination/join/validate_compressed";
/// `JoinHelper.START_JOIN_ACTION_NAME`.
pub const START_JOIN: &str = "internal:cluster/coordination/start_join";
/// `PublicationTransportHandler.PUBLISH_STATE_ACTION_NAME`.
pub const PUBLISH_STATE: &str = "internal:cluster/coordination/publish_state";
/// `PublicationTransportHandler.PUBLISH_REMOTE_STATE_ACTION_NAME`: remote
/// publication, which a document-replication cluster does not use; not
/// answered.
pub const PUBLISH_REMOTE_STATE: &str = "internal:cluster/coordination/publish_remote_state";
/// `PublicationTransportHandler.COMMIT_STATE_ACTION_NAME`.
pub const COMMIT_STATE: &str = "internal:cluster/coordination/commit_state";
/// `FollowersChecker.FOLLOWER_CHECK_ACTION_NAME`.
pub const FOLLOWER_CHECK: &str = "internal:coordination/fault_detection/follower_check";
/// `LeaderChecker.LEADER_CHECK_ACTION_NAME`.
pub const LEADER_CHECK: &str = "internal:coordination/fault_detection/leader_check";
/// `PreVoteCollector.REQUEST_PRE_VOTE_ACTION_NAME`: sent only to
/// cluster-manager-eligible nodes.
pub const REQUEST_PRE_VOTE: &str = "internal:cluster/request_pre_vote";

/// The actions a follower answers: the host registers these, and [`JOIN`]
/// on a cluster-manager-eligible node, which stands for election.
pub const ANSWERED: [&str; 9] = [
    REQUEST_PEERS,
    VALIDATE_JOIN,
    VALIDATE_COMPRESSED_JOIN,
    START_JOIN,
    PUBLISH_STATE,
    COMMIT_STATE,
    FOLLOWER_CHECK,
    LEADER_CHECK,
    REQUEST_PRE_VOTE,
];
