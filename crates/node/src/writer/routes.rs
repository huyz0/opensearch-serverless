//! The cluster seam a writer routes through.

use oss_rest::Exception;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned, Purpose};
use oss_writer::index::Fetched;

/// The kind a forward's failure carries when the peer answered that it does
/// not own the shard.
pub const NOT_OWNER: &str = "not_shard_owner_exception";

/// An owner lookup or operation that could not complete a refresh.
#[derive(Debug, PartialEq, Eq)]
pub enum RefreshFailure {
    /// No available owner could answer for this shard.
    Unavailable(String),
    /// The operation failed.
    Failed(String),
}

impl RefreshFailure {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Unavailable(reason) | Self::Failed(reason) => reason,
        }
    }
}

/// What a writer asks of the rest of the cluster: which indexes exist,
/// who owns a shard it does not hold, and how to send that owner a group.
pub trait Routes: Send + Sync {
    /// The same key must be used for forwarding, hand-back and capacity
    /// decisions. Direct deployments place individual shards.
    fn placement_key<'a>(
        &self,
        index: &'a str,
        shard: u32,
    ) -> oss_cluster::placement::ShardKey<'a> {
        oss_cluster::placement::ShardKey::new(index, i32::try_from(shard).unwrap_or(i32::MAX))
    }

    /// The index called `name`, if there is one.
    fn index(&self, name: &str) -> Option<IndexInfo>;

    /// The index a document API naming `name` acts on: the index itself, or
    /// the member of an alias `purpose` picks, whose name differs from
    /// `name`. Routes that know no alias answer [`Routes::index`].
    ///
    /// # Errors
    ///
    /// Core's refusal of an alias with no member for `purpose`; a
    /// `store_unavailable_exception` when the store did not answer the lookup.
    fn resolve(&self, name: &str, _purpose: Purpose) -> Result<Option<IndexInfo>, Exception> {
        Ok(self.index(name))
    }

    /// The index called `name` as a cache already holds it, however old,
    /// with no request; none when nothing holds it.
    fn cached(&self, _name: &str) -> Option<IndexInfo> {
        None
    }

    /// Who owns `shard` of `index`, asked when this node does not hold it.
    fn owner(&self, index: &IndexInfo, shard: u32) -> Owner;

    /// Who would own `shard` of `index` with node `left_out` left out of
    /// placement: where a group goes when that owner's lease ran out while
    /// the view still names it. A route without placement names this node.
    fn owner_without(&self, _index: &IndexInfo, _shard: u32, _left_out: &str) -> Owner {
        Owner::Local
    }

    /// Sends a group to the node that owns its shard, once, and answers
    /// each item's outcome in the group's order.
    fn forward(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult>;

    /// Asks the node that owns `shard` to refresh it. A route that never
    /// names another owner has nothing to ask.
    fn refresh_remote(&self, _node: &str, _index: &IndexInfo, _shard: u32) -> Result<(), String> {
        Err("the shard is held by another node".to_owned())
    }

    /// Refreshes a remote shard while preserving owner availability.
    ///
    /// # Errors
    ///
    /// An unavailable owner or a failed refresh operation.
    fn refresh_remote_outcome(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<(), RefreshFailure> {
        self.refresh_remote(node, index, shard)
            .map_err(RefreshFailure::Unavailable)
    }

    /// Asks node `node` for the live root documents of `shard`, which it
    /// holds, after a refresh that publishes nothing, waiting at most
    /// `wait`; with `open`, the node may open the shard to count it. A
    /// route that never names another owner has no one to ask.
    ///
    /// # Errors
    ///
    /// The node not reached, not holding the shard, or its refresh failing.
    fn count_remote(
        &self,
        _node: &str,
        _index: &IndexInfo,
        _shard: u32,
        _wait: std::time::Duration,
        _open: bool,
    ) -> Result<u64, String> {
        Err("the shard is held by another node".to_owned())
    }

    /// Asks node `node` for a page of at most `max` live documents of a
    /// shard it holds, after the id `after`, waiting at most `wait`.
    ///
    /// # Errors
    ///
    /// The node not reached, not holding the shard, or its read failing.
    fn ids_remote(
        &self,
        _node: &str,
        _index: &IndexInfo,
        _shard: u32,
        _after: Option<&str>,
        _max: u32,
        _wait: std::time::Duration,
    ) -> Result<Vec<oss_transport::actions::migrate::PageDoc>, String> {
        Err("the shard is held by another node".to_owned())
    }

    /// Asks node `node` to seal `shard` of `index` for a slot move, or to
    /// lift its seal (`sealed` false), waiting at most `wait`. A route that
    /// never names another owner has no one to ask.
    ///
    /// # Errors
    ///
    /// The node not reached, or its seal refused, naming the live holder
    /// when the node knows it.
    fn seal_remote(
        &self,
        _node: &str,
        _index: &IndexInfo,
        _shard: u32,
        _sealed: bool,
        _wait: std::time::Duration,
    ) -> Result<(), super::OpenRefused> {
        // ALLOC: error path; one message.
        Err("no transport to ask another node to seal".to_owned().into())
    }

    /// Tells node `node` that the record of migration `id` changed, so its
    /// run reads it now: whether the run is there. A route with no
    /// transport tells no one.
    ///
    /// # Errors
    ///
    /// The node not reached.
    fn nudge_remote(&self, _node: &str, _id: &str) -> Result<bool, String> {
        Err("no transport to tell another node".to_owned())
    }

    /// Tells node `node` that follow `follower` started or stopped: whether
    /// a follow worker there was told. A route with no transport tells no
    /// one.
    ///
    /// # Errors
    ///
    /// The node not reached.
    fn follow_nudge_remote(&self, _node: &str, _follower: &str) -> Result<bool, String> {
        Err("no transport to tell another node".to_owned())
    }

    /// Asks node `node`, a leader bucket's poller, for the members that
    /// moved. A route with no transport asks no one.
    ///
    /// # Errors
    ///
    /// The node not reached.
    fn leader_poll_remote(
        &self,
        _node: &str,
        _ask: &oss_transport::actions::leader_poll::LeaderPollRequest,
    ) -> Result<oss_transport::actions::leader_poll::LeaderPollResponse, String> {
        Err("no transport to ask another node".to_owned())
    }

    /// Asks node `node` to resume migration `id`, whose node is gone:
    /// whether its run now runs there. A route with no transport asks no
    /// one.
    ///
    /// # Errors
    ///
    /// The node not reached, or the resume failing there.
    fn adopt_remote(&self, _node: &str, _id: &str) -> Result<bool, String> {
        Err("no transport to ask another node".to_owned())
    }

    /// Asks node `node` to prepare `shard` of the index named and of the
    /// uuid given, held here at `term` with its commit at `generation`,
    /// before it is handed over, naming the `readers` this node counts as
    /// having it open. A route with no transport cannot ask, which
    /// is [`PrepareOutcome::Unsupported`]; a route that has one but cannot
    /// reach the node answers [`PrepareOutcome::Failed`], and the shard
    /// stays this pass.
    fn prepare_remote(
        &self,
        _node: &str,
        _index: (&str, &str),
        _shard: u32,
        _term: i64,
        _generation: i64,
        _readers: Vec<String>,
    ) -> PrepareOutcome {
        PrepareOutcome::Unsupported
    }

    /// Tells node `node` that the head of `shard` of the index named and
    /// of the uuid given was handed to it, as `head` (its bytes), with the
    /// commit register at `generation` (-1 unknown): whether it opened the
    /// shard. A route with no transport tells no one; the shard then opens
    /// on its next write.
    fn handed_remote(
        &self,
        _node: &str,
        _index: (&str, &str),
        _shard: u32,
        _head: &[u8],
        _generation: i64,
    ) -> bool {
        false
    }

    /// Asks the node that owns `shard` for the live document `id`. A route
    /// that never names another owner has nothing to ask.
    fn get_remote(
        &self,
        _node: &str,
        _index: &IndexInfo,
        _shard: u32,
        _id: &str,
    ) -> Result<Option<Fetched>, String> {
        Err("the shard is held by another node".to_owned())
    }

    /// As [`Routes::get_remote`], reading what is not yet refreshed only
    /// when `realtime`. A route that cannot say asks for the realtime read.
    fn get_remote_as(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        id: &str,
        _realtime: bool,
    ) -> Result<Option<Fetched>, String> {
        self.get_remote(node, index, shard, id)
    }
}

/// What a node asked to prepare a shard answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareOutcome {
    /// It prepared the shard: its process's ephemeral id.
    Ready(String),
    /// It would not, and why: the shard does not move this pass.
    Refused(String),
    /// It does not know the action (a Java node), or the route cannot ask:
    /// the shard moves as it did before.
    Unsupported,
    /// The call failed, and how: the shard does not move this pass.
    Failed(String),
}

#[cfg(test)]
#[path = "routes_tests.rs"]
mod tests;
