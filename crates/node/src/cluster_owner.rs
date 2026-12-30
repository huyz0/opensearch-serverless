//! The cluster half of the writer's routes: who owns a shard this node does
//! not hold, and how a group reaches that owner.
//!
//! The owner is rendezvous placement over the leases the node already holds,
//! so a lookup reads no blob; every node over the same leases names the same
//! owner, and the shard head's conditional write is what makes one node the
//! owner in fact.

use std::sync::Arc;

use oss_cluster::placement::{ShardKey, owner, takes_shards};
use oss_format::NodeLease;
use oss_rest::Exception;
use oss_transport::actions::placement::{HandedResponse, PrepareRequest, PrepareResponse};
use oss_transport::actions::read::GetRequest;
use oss_transport::actions::tail::ShardRef;
use oss_transport::actions::write::BulkRequest;
use oss_transport::client::CallError;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned, Purpose};
use oss_writer::index::Fetched;

use crate::departed::Departed;

mod not_sent;
mod owner_cache;
mod refresh;
mod send;
mod wire;
use crate::forward::ForwardError;
use crate::push_link::Leases;
use crate::read_forward::GetSend;
use crate::writer::{PrepareOutcome, RefreshFailure, Routes};
pub(crate) use not_sent::{
    REFUSED_MARK, UNAVAILABLE_MARK, UNREACHED_MARK, wire_reason, without_marks,
};
pub use send::BulkSend;
use wire::failed_all;
use wire::{operation, result_of};

/// Which indexes exist.
pub trait IndexSource: Send + Sync {
    /// The index called `name`, if there is one.
    fn index(&self, name: &str) -> Option<IndexInfo>;

    /// The index called `name` as a cache already holds it, with no
    /// request; none when nothing holds it.
    fn cached(&self, _name: &str) -> Option<IndexInfo> {
        None
    }

    /// As [`Routes::resolve`]: an alias's member for `purpose`.
    ///
    /// # Errors
    ///
    /// Core's refusal of an alias with no member for `purpose`; a
    /// `store_unavailable_exception` when the store did not answer the lookup.
    fn resolve(&self, name: &str, _purpose: Purpose) -> Result<Option<IndexInfo>, Exception> {
        Ok(self.index(name))
    }
}

/// [`Routes`] over the cluster's leases and the transport.
pub struct ClusterRoutes<S, L, B> {
    indexes: S,
    leases: L,
    send: B,
    self_id: String,
    reads: Option<Arc<dyn GetSend>>,
    gone: Arc<Departed>,
    owners: owner_cache::OwnerCache,
    partitions: Option<oss_blob::branch::live::Partitions>,
}

/// The kind a forward's failure carries when the owner refused the
/// connection and its lease is revoked: nothing was sent, and the shard
/// has another owner now.
pub const OWNER_GONE: &str = "owner_gone_exception";

impl<S: IndexSource, L: Leases, B: BulkSend> ClusterRoutes<S, L, B> {
    /// Routes for node `self_id`: indexes from `indexes`, members from
    /// `leases`, groups sent with `send`.
    pub fn new(indexes: S, leases: L, send: B, self_id: &str) -> Self {
        Self {
            indexes,
            leases,
            send,
            // ALLOC: one id, once a node.
            self_id: self_id.to_owned(),
            reads: None,
            gone: Arc::default(),
            owners: owner_cache::OwnerCache::default(),
            partitions: None,
        }
    }

    /// For a partitioned live source, place a whole publication partition
    /// on one live ingest node using the ordinary cached lease view.
    #[must_use]
    pub fn with_publication_partitions(mut self, enabled: bool) -> Self {
        self.partitions = enabled.then_some(oss_blob::branch::live::Partitions::Standard);
        self
    }

    /// Use the placement scheme read from the source control register.
    #[must_use]
    pub fn with_journals(mut self, layout: Option<oss_blob::branch::live::Partitions>) -> Self {
        self.partitions = layout;
        self
    }

    /// The owner of `shard` of `index` among the live writers of `leases`
    /// that are not left out of placement.
    fn place(
        &self,
        leases: &[NodeLease],
        index: &IndexInfo,
        shard: u32,
        left_out: Option<&str>,
    ) -> Owner {
        let key = self.placement_key(&index.name, shard);
        let ids = leases
            .iter()
            .filter(|l| live_writer(l) && !self.gone.is(&l.node_id, &l.ephemeral_id))
            .filter(|l| left_out != Some(l.node_id.as_str()))
            .map(|l| l.node_id.as_str());
        match owner(key, ids) {
            Some(id) if id != self.self_id => Owner::Node(id.to_owned()),
            _ => Owner::Local,
        }
    }

    /// Places no shard on the process of `node` whose lease this node holds.
    fn mark_gone(&self, node: &str) {
        let held = self.leases.current();
        if let Some(lease) = held.iter().find(|l| l.node_id == node) {
            self.gone.mark(&lease.node_id, &lease.ephemeral_id);
        }
    }

    fn is_departed(&self, node: &str) -> bool {
        let held = self.leases.current();
        held.iter()
            .any(|l| l.node_id == node && self.gone.is(&l.node_id, &l.ephemeral_id))
    }

    /// The same, sharing the set of processes left out of placement, which
    /// a peer's leave announce also fills.
    #[must_use]
    pub fn with_departed(mut self, departed: Arc<Departed>) -> Self {
        self.gone = departed;
        self
    }

    /// The same, forwarding a get of a shard another node owns with `reads`.
    #[must_use]
    pub fn with_reads(mut self, reads: Arc<dyn GetSend>) -> Self {
        self.reads = Some(reads);
        self
    }
}

/// Whether a member of the view takes writes. The stamp is not read: a
/// refresh keeps a lease's copy until it runs out, so a live node's copy
/// can pass its stamp for up to a renewal before the next refresh reads
/// the renewed one, and the refresh itself drops a lease that lapsed.
pub(crate) fn live_writer(lease: &NodeLease) -> bool {
    !lease.revoked && takes_shards(lease)
}

/// What a peer's refusal carries when it does not own the shard: the typed
/// marker its message ends with.
pub(crate) const NOT_OWNER_MARK: &str = "[serverless:not_owner]";

impl<S: IndexSource, L: Leases, B: BulkSend> Routes for ClusterRoutes<S, L, B> {
    fn placement_key<'a>(&self, index: &'a str, shard: u32) -> ShardKey<'a> {
        if let Some(layout) = self.partitions {
            oss_cluster::placement::journal_key(layout, index, shard)
        } else {
            ShardKey::new(index, i32::try_from(shard).unwrap_or(i32::MAX))
        }
    }

    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.indexes.index(name)
    }

    fn cached(&self, name: &str) -> Option<IndexInfo> {
        self.indexes.cached(name)
    }

    fn resolve(&self, name: &str, purpose: Purpose) -> Result<Option<IndexInfo>, Exception> {
        self.indexes.resolve(name, purpose)
    }

    fn owner(&self, index: &IndexInfo, shard: u32) -> Owner {
        // Read before the view and the placement, so a departure that lands
        // meanwhile is seen by the next lookup.
        let marks = self.gone.marks();
        let quiet = self.gone.quiet();
        let leases = self.leases.current();
        if !quiet {
            return self.place(&leases, index, shard, None);
        }
        // Thousands of logical shards sharing one journal need one ranking
        // per membership view. Direct sources retain their exact shard key.
        let key = self
            .partitions
            .map_or((index.name.as_str(), shard), |layout| {
                ("", u32::from(layout.partition(&index.name, shard)))
            });
        self.owners.owner(&leases, marks, key, || {
            self.place(&leases, index, shard, None)
        })
    }

    fn owner_without(&self, index: &IndexInfo, shard: u32, left_out: &str) -> Owner {
        // No cache: asked only after a forward to a lapsed owner.
        self.place(&self.leases.current(), index, shard, Some(left_out))
    }

    fn refresh_remote(&self, node: &str, index: &IndexInfo, shard: u32) -> Result<(), String> {
        self.refresh_remote_outcome(node, index, shard)
            .map_err(RefreshFailure::into_message)
    }

    fn refresh_remote_outcome(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<(), RefreshFailure> {
        self.ask_refresh(node, index, shard)
    }

    fn count_remote(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        wait: std::time::Duration,
        open: bool,
    ) -> Result<u64, String> {
        self.ask_count(node, index, shard, wait, open)
    }

    fn ids_remote(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        after: Option<&str>,
        max: u32,
        wait: std::time::Duration,
    ) -> Result<Vec<oss_transport::actions::migrate::PageDoc>, String> {
        self.ask_ids(node, index, shard, (after, max), wait)
    }

    fn nudge_remote(&self, node: &str, id: &str) -> Result<bool, String> {
        self.ask_nudge(node, oss_transport::actions::migrate::NUDGE_ACTION, id)
    }

    fn adopt_remote(&self, node: &str, id: &str) -> Result<bool, String> {
        self.ask_nudge(node, oss_transport::actions::migrate::ADOPT_ACTION, id)
    }

    fn follow_nudge_remote(&self, node: &str, follower: &str) -> Result<bool, String> {
        self.ask_nudge(
            node,
            oss_transport::actions::migrate::FOLLOW_NUDGE_ACTION,
            follower,
        )
    }

    fn prepare_remote(
        &self,
        node: &str,
        (index_name, index_uuid): (&str, &str),
        shard: u32,
        term: i64,
        generation: i64,
        readers: Vec<String>,
    ) -> PrepareOutcome {
        let Ok(number) = i32::try_from(shard) else {
            return PrepareOutcome::Failed("a shard number past the wire's range".to_owned());
        };
        let request = PrepareRequest {
            parent: oss_transport::stream::TaskId::default(),
            shard: ShardRef {
                // ALLOC: one request's strings.
                index_name: index_name.to_owned(),
                index_uuid: index_uuid.to_owned(),
                shard: number,
            },
            // ALLOC: as above.
            from: self.self_id.clone(),
            term,
            generation,
            readers: crate::prepare_handler::readers_to_carry(readers, node, &self.self_id),
        };
        match self.send.prepare(node, &request) {
            Ok(PrepareResponse {
                ephemeral_id: Some(id),
                refused: None,
            }) => PrepareOutcome::Ready(id),
            Ok(PrepareResponse { refused, .. }) => PrepareOutcome::Refused(
                // ALLOC: error path; one message.
                refused.unwrap_or_else(|| "the node did not prepare the shard".to_owned()),
            ),
            Err(ForwardError::Failed(CallError::Remote(e))) if e.is_action_not_found() => {
                PrepareOutcome::Unsupported
            }
            // ALLOC: error path; one message.
            Err(e) => PrepareOutcome::Failed(format!("{e:?}")),
        }
    }

    fn handed_remote(
        &self,
        node: &str,
        (index_name, index_uuid): (&str, &str),
        shard: u32,
        head: &[u8],
        generation: i64,
    ) -> bool {
        let Some(request) = crate::forward::handed_word(
            &self.self_id,
            (index_name, index_uuid),
            shard,
            head,
            generation,
        ) else {
            return false;
        };
        matches!(
            self.send.handed(node, &request),
            Ok(HandedResponse { opened: true })
        )
    }

    fn get_remote(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        id: &str,
    ) -> Result<Option<Fetched>, String> {
        self.get_remote_as(node, index, shard, id, true)
    }

    fn get_remote_as(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        id: &str,
        realtime: bool,
    ) -> Result<Option<Fetched>, String> {
        let reads = self
            .reads
            .as_ref()
            .ok_or_else(|| "this node does not forward reads".to_owned())?;
        let request = GetRequest {
            // ALLOC: one request's strings.
            index: index.name.clone(),
            index_uuid: Some(index.uuid.clone()),
            shard: i32::try_from(shard).unwrap_or(i32::MAX),
            id: id.to_owned(),
            realtime,
            ..GetRequest::default()
        };
        // ALLOC: error path; one message.
        let answer = reads
            .get(node, &request)
            .map_err(|e| format!("the owner could not be asked for the document: {e}"))?;
        if !answer.found {
            return Ok(None);
        }
        Ok(Some(Fetched {
            version: answer.version,
            seq_no: answer.seq_no,
            primary_term: answer.primary_term,
            source: answer.source.unwrap_or_default().into_bytes(),
            routing: answer.routing,
        }))
    }

    fn forward(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        // ALLOC: one slot an item; `None` for an item not sent.
        let mut refused: Vec<Option<&'static str>> = Vec::with_capacity(group.len());
        // ALLOC: one operation an item sent.
        let mut operations = Vec::with_capacity(group.len());
        for item in group {
            match operation(item) {
                Ok(op) => {
                    operations.push(op);
                    refused.push(None);
                }
                Err(why) => refused.push(Some(why)),
            }
        }
        let sent = operations.len();
        let mut outcomes = Vec::new();
        let migration = match wire::migration_of(group) {
            Ok(migration) => migration,
            Err(why) => return failed_all(group, 500, "illegal_state_exception", why),
        };
        if !operations.is_empty() {
            let request = BulkRequest {
                index: index.name.clone(),
                shard: i32::try_from(shard).unwrap_or(i32::MAX),
                operations,
                index_uuid: Some(index.uuid.clone()),
                migration,
                ..BulkRequest::default()
            };
            match self.send.bulk(node, &request) {
                Ok(response) if response.outcomes.len() > sent => {
                    return failed_all(
                        group,
                        502,
                        "forwarded_write_exception",
                        "the owner answered more outcomes than items",
                    );
                }
                Ok(response) => outcomes = response.outcomes,
                Err(e @ ForwardError::Unread) => {
                    return failed_all(group, 400, "illegal_argument_exception", &e.to_string());
                }
                Err(ForwardError::TooLarge) => {
                    return failed_all(
                        group,
                        413,
                        "content_too_long_exception",
                        "the bulk is too large to forward",
                    );
                }
                Err(ForwardError::Failed(CallError::Refused)) if self.is_departed(node) => {
                    // The node said it was leaving and its port is closed now.
                    return failed_all(group, 503, OWNER_GONE, "the owner left");
                }
                Err(ForwardError::Failed(CallError::Refused)) => {
                    // Nothing listens on the owner's port and its lease still
                    // stands: nothing was delivered, so the group may be
                    // placed again.
                    return failed_all(
                        group,
                        503,
                        "unavailable_shards_exception",
                        &format!("the forward failed: Refused {REFUSED_MARK}"),
                    );
                }
                Err(e @ (ForwardError::Lapsed | ForwardError::Failed(CallError::Unreached))) => {
                    return not_sent::failed(group, &e);
                }
                Err(e @ (ForwardError::Gone | ForwardError::NoPeer)) => {
                    // The owner's lease is revoked or released: nothing was sent.
                    self.mark_gone(node);
                    return failed_all(group, 503, OWNER_GONE, &e.to_string());
                }
                Err(e) => {
                    let why = e.to_string();
                    let kind = if why.contains(NOT_OWNER_MARK) {
                        self.owners.clear();
                        crate::writer::NOT_OWNER
                    } else {
                        "unavailable_shards_exception"
                    };
                    return failed_all(group, 503, kind, &why);
                }
            }
        }
        let mut answered = outcomes.iter();
        refused
            .into_iter()
            .map(|why| match why {
                Some(reason) => ItemResult::Failed {
                    status: 400,
                    error: Exception::new("illegal_argument_exception", reason),
                },
                None => answered.next().map_or_else(
                    || ItemResult::Failed {
                        status: 502,
                        error: Exception::new(
                            "forwarded_write_exception",
                            "the owner answered fewer outcomes than items",
                        ),
                    },
                    |o| result_of(o, index, shard),
                ),
            })
            // ALLOC: one result an item of the group.
            .collect()
    }
}
