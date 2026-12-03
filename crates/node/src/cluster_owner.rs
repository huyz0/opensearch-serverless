//! The cluster half of the writer's routes: who owns a shard this node does
//! not hold, and how a group reaches that owner.
//!
//! The owner is rendezvous placement over the leases the node already holds,
//! so a lookup reads no blob; every node over the same leases names the same
//! owner, and the shard head's conditional write is what makes one node the
//! owner in fact.

use std::sync::Arc;

use oss_cluster::placement::{ROLE_INGEST, ShardKey, has_role, owner};
use oss_format::NodeLease;
use oss_rest::{Exception, Meta};
use oss_transport::actions::placement::{
    HandedRequest, HandedResponse, PrepareRequest, PrepareResponse,
};
use oss_transport::actions::read::GetRequest;
use oss_transport::actions::tail::ShardRef;
use oss_transport::actions::write::{BulkOperation, BulkOutcome, BulkRequest, BulkResponse};
use oss_transport::client::CallError;
use oss_writer::bulk::{IndexInfo, ItemResult, Kind, Owner, Planned};
use oss_writer::index::{Fetched, Outcome, Written};

use crate::departed::Departed;
use crate::forward::{BulkForwarder, ForwardError};
use crate::push_link::Leases;
use crate::read_forward::GetSend;
use crate::writer::{PrepareOutcome, Routes};

/// Which indexes exist.
pub trait IndexSource: Send + Sync {
    /// The index called `name`, if there is one.
    fn index(&self, name: &str) -> Option<IndexInfo>;

    /// The index called `name` as a cache already holds it, with no
    /// request; none when nothing holds it.
    fn cached(&self, _name: &str) -> Option<IndexInfo> {
        None
    }
}

/// The call a forward makes to an owner.
pub trait BulkSend: Send + Sync {
    /// Sends `request` to node `node_id` and reads its answer.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the owner gone, or the call failed.
    fn bulk(&self, node_id: &str, request: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError>;

    /// Asks node `node_id` to prepare a shard about to be handed to it. A
    /// sender with no transport asks no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn prepare(
        &self,
        _node_id: &str,
        _request: &PrepareRequest,
    ) -> Result<PrepareResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }

    /// Tells node `node_id` a shard's head was handed to it. A sender with
    /// no transport tells no one.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    fn handed(
        &self,
        _node_id: &str,
        _request: &HandedRequest,
    ) -> Result<HandedResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }
}

impl<L: Leases> BulkSend for BulkForwarder<L> {
    fn bulk(&self, node_id: &str, request: &BulkRequest<'_>) -> Result<BulkResponse, ForwardError> {
        BulkForwarder::bulk(self, node_id, request)
    }

    fn prepare(
        &self,
        node_id: &str,
        request: &PrepareRequest,
    ) -> Result<PrepareResponse, ForwardError> {
        BulkForwarder::prepare(self, node_id, request)
    }

    fn handed(
        &self,
        node_id: &str,
        request: &HandedRequest,
    ) -> Result<HandedResponse, ForwardError> {
        BulkForwarder::handed(self, node_id, request)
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
    !lease.revoked && has_role(lease, ROLE_INGEST)
}

fn failed_all(
    group: &[Planned<'_>],
    status: u16,
    kind: &'static str,
    reason: &str,
) -> Vec<ItemResult> {
    group
        .iter()
        .map(|_| ItemResult::Failed {
            status,
            error: Exception::new(kind, reason),
        })
        // ALLOC: one result an item of the group.
        .collect()
}

/// What a peer's refusal carries when it does not own the shard: the typed
/// marker its message ends with.
pub(crate) const NOT_OWNER_MARK: &str = "[serverless:not_owner]";

/// The wire form of one item, or why it cannot be sent.
fn operation<'i>(item: &'i Planned<'_>) -> Result<BulkOperation<'i>, &'static str> {
    let a = &item.op.action;
    let deletion = match a.kind {
        Kind::Update => return Err("an update cannot be forwarded"),
        Kind::Delete => true,
        Kind::Index | Kind::Create => false,
    };
    // Borrowed from the parsed item: the request is encoded before the
    // item is dropped, so the source is held once.
    let source = if deletion {
        std::borrow::Cow::Borrowed("")
    } else {
        std::borrow::Cow::Borrowed(
            std::str::from_utf8(&item.op.source)
                .map_err(|_| "the document source is not valid UTF-8")?,
        )
    };
    Ok(BulkOperation {
        // ALLOC: one id an item.
        id: item.id.to_owned(),
        source,
        deletion,
        if_seq_no: a.expect.if_seq_no,
        if_primary_term: a.expect.if_primary_term,
        require_absent: a.kind == Kind::Create || a.create,
        routing: a.routing.clone(),
    })
}

fn result_of(outcome: &BulkOutcome, index: &IndexInfo, shard: u32) -> ItemResult {
    if let Some(reason) = &outcome.failure {
        let (status, kind) = if outcome.conflict {
            (409, "version_conflict_engine_exception")
        } else if outcome.retryable {
            (429, "es_rejected_execution_exception")
        } else {
            (500, "forwarded_write_exception")
        };
        return ItemResult::Failed {
            status,
            error: Exception::new(kind, reason.clone())
                // ALLOC: three short fields an item that failed.
                .with_meta("index", Meta::Str(index.name.clone()))
                .with_meta("shard", Meta::Str(shard.to_string()))
                .with_meta("index_uuid", Meta::Str(index.uuid.clone())),
        };
    }
    let kind = match (outcome.deletion, outcome.found, outcome.created) {
        (true, true, _) => Outcome::Deleted,
        (true, false, _) => Outcome::NotFound,
        (false, _, true) => Outcome::Created,
        (false, _, false) => Outcome::Updated,
    };
    ItemResult::Written {
        written: Written {
            outcome: kind,
            version: outcome.version,
            seq_no: outcome.seq_no,
            primary_term: outcome.primary_term,
        },
        forced_refresh: false,
    }
}

impl<S: IndexSource, L: Leases, B: BulkSend> Routes for ClusterRoutes<S, L, B> {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.indexes.index(name)
    }

    fn cached(&self, name: &str) -> Option<IndexInfo> {
        self.indexes.cached(name)
    }

    fn owner(&self, index: &IndexInfo, shard: u32) -> Owner {
        let leases = self.leases.current();
        let key = ShardKey::new(&index.name, i32::try_from(shard).unwrap_or(i32::MAX));
        let ids = leases
            .iter()
            .filter(|l| live_writer(l) && !self.gone.is(&l.node_id, &l.ephemeral_id))
            .map(|l| l.node_id.as_str());
        match owner(key, ids) {
            Some(id) if id != self.self_id => Owner::Node(id.to_owned()),
            _ => Owner::Local,
        }
    }

    fn refresh_remote(&self, node: &str, index: &IndexInfo, shard: u32) -> Result<(), String> {
        // No operations: the owner refreshes the shard and answers.
        let request = BulkRequest {
            index: index.name.clone(),
            shard: i32::try_from(shard).unwrap_or(i32::MAX),
            index_uuid: Some(index.uuid.clone()),
            refresh: true,
            ..BulkRequest::default()
        };
        match self.send.bulk(node, &request) {
            Ok(response) if response.refreshed => Ok(()),
            Ok(_) => Err("the owner did not refresh the shard".to_owned()),
            Err(e) => Err(format!("the owner could not be asked to refresh: {e:?}")),
        }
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
        if !operations.is_empty() {
            let request = BulkRequest {
                index: index.name.clone(),
                shard: i32::try_from(shard).unwrap_or(i32::MAX),
                operations,
                index_uuid: Some(index.uuid.clone()),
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
                Err(ForwardError::TooLarge) => {
                    return failed_all(
                        group,
                        413,
                        "content_too_long_exception",
                        "the bulk is too large to forward",
                    );
                }
                Err(ForwardError::Failed(oss_transport::client::CallError::Refused))
                    if self.is_departed(node) =>
                {
                    // The node said it was leaving and its port is closed now.
                    return failed_all(group, 503, OWNER_GONE, "the owner left");
                }
                Err(e @ (ForwardError::Gone | ForwardError::NoPeer)) => {
                    // The owner's lease is revoked or released: nothing was sent.
                    self.mark_gone(node);
                    return failed_all(group, 503, OWNER_GONE, &e.to_string());
                }
                Err(e) => {
                    let why = e.to_string();
                    let kind = if why.contains(NOT_OWNER_MARK) {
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
