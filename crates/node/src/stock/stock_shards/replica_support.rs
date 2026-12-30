//! What the replica phase tests share: the replica phases of syncs,
//! writes, refreshes and flushes as a primary sends them.

use oss_stock_wire::bulk::{
    BulkItemRequest, BulkItemResponse, BulkShardRequest, Concrete, DeleteRequest, DocWriteRequest,
    DocWriteResponse, IndexRequest, ItemFailure, RefreshPolicy, ReplicaCheckpoints,
    ReplicationHeader, ResponseKind, ShardInfo, Target,
};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::exception::WireException;
use oss_stock_wire::replication::actions::GLOBAL_CHECKPOINT_SYNC_REPLICA;
use oss_stock_wire::replication::{
    GlobalCheckpointSyncRequest, ResyncReplicationRequest, RetentionLeaseBackgroundSyncRequest,
    RetentionLeases,
};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use oss_stock_wire::cluster_shard::actions;
use oss_transport::client::CallError;
use oss_transport::exception::RemoteException;
use oss_transport::node::DiscoveryNode;
use oss_transport::server::Handlers;
use oss_transport::stream::{Output, TaskId};

use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};

use super::super::data_plane::Engine;
use super::super::shard_actions::{Copy, SearchAsk, Searched, Shards};
use super::StockShards;
use super::peers::PeerCall;

use super::super::data_plane::INDEX;
use super::recovery_support::{call, encode, remote, shard};

/// The copy, term and global checkpoint a replica phase is sent with.
#[derive(Clone, Copy)]
pub(super) struct To<'a> {
    pub(super) allocation_id: &'a str,
    pub(super) primary_term: i64,
    pub(super) global_checkpoint: i64,
}

fn header(target: Target) -> ReplicationHeader {
    ReplicationHeader {
        parent: TaskId::EMPTY,
        target,
        wait_for_active_shards: -2,
        timeout: TimeValue::millis(60_000),
        routed_version: 0,
    }
}

fn full() -> ReplicationHeader {
    header(Target::Full {
        shard: Some(shard()),
        index: INDEX.into(),
    })
}

fn concrete<R>(to: To<'_>, request: R) -> Concrete<R> {
    Concrete {
        target_allocation_id: to.allocation_id.into(),
        primary_term: to.primary_term,
        replica: Some(ReplicaCheckpoints {
            global_checkpoint: to.global_checkpoint,
            max_seq_no_of_updates_or_deletes: -2,
        }),
        request,
    }
}

/// A sync's replica phase, as a primary sends it.
pub(super) fn sync_body(
    action: &str,
    allocation_id: &str,
    primary_term: i64,
    global_checkpoint: i64,
) -> Vec<u8> {
    let to = To {
        allocation_id,
        primary_term,
        global_checkpoint,
    };
    if action == GLOBAL_CHECKPOINT_SYNC_REPLICA {
        let c = concrete(to, GlobalCheckpointSyncRequest { header: full() });
        encode(|o| c.write(o, |r, o| r.write(o)))
    } else {
        let c = concrete(
            to,
            RetentionLeaseBackgroundSyncRequest {
                header: full(),
                leases: RetentionLeases {
                    primary_term: 1,
                    version: 1,
                    leases: Vec::new(),
                },
            },
        );
        encode(|o| c.write(o, |r, o| r.write(o)))
    }
}

/// One item of a replicated bulk, with what its primary did.
pub(super) enum Item<'a> {
    /// Indexed at a sequence number and version.
    Index(&'a str, i64, i64),
    /// Deleted at a sequence number and version.
    Delete(&'a str, i64, i64),
    /// Deleted at a sequence number and version, with custom routing.
    RoutedDelete(&'a str, &'a str, i64, i64),
    /// Indexed at a sequence number, its source in a media type.
    Media(&'a str, i64, &'a str),
    /// Failed after the primary gave it a sequence number.
    Failed(&'a str, i64),
    /// Failed after the primary gave it a sequence number, naming no term,
    /// as a primary of an older version does.
    FailedNoTerm(&'a str, i64),
    /// Failed before it had one.
    Unnumbered(&'a str),
    /// An update the primary answered as a no-op.
    Noop(&'a str),
}

fn index_request(id: &str) -> IndexRequest {
    IndexRequest {
        header: header(Target::Thin {
            index: Some(INDEX.into()),
        }),
        refresh: RefreshPolicy::None,
        id: Some(id.into()),
        routing: None,
        source: format!(r#"{{"from":"{id}"}}"#).into_bytes(),
        op_type: 0,
        version: -3,
        version_type: 0,
        pipeline: None,
        final_pipeline: None,
        system_ingest_pipeline: None,
        pipeline_resolved: false,
        is_retry: false,
        auto_generated_timestamp: -1,
        content_type: Some("application/json".into()),
        if_seq_no: -2,
        if_primary_term: 0,
        require_alias: false,
    }
}

fn delete_request(id: &str) -> DeleteRequest {
    DeleteRequest {
        header: header(Target::Thin {
            index: Some(INDEX.into()),
        }),
        refresh: RefreshPolicy::None,
        id: id.into(),
        routing: None,
        version: -3,
        version_type: 0,
        if_seq_no: -2,
        if_primary_term: 0,
    }
}

fn written(
    kind: ResponseKind,
    id: &str,
    (seq_no, version): (i64, i64),
    (result, primary_term): (u8, i64),
) -> DocWriteResponse {
    DocWriteResponse {
        kind,
        shard_info: ShardInfo::default(),
        id: id.into(),
        version,
        seq_no,
        primary_term,
        forced_refresh: false,
        result,
        get: None,
    }
}

fn failure(id: &str, seq_no: i64, term: i64) -> ItemFailure {
    ItemFailure {
        index: INDEX.into(),
        id: Some(id.into()),
        cause: WireException::new(remote(14, "a mapper refused it")),
        seq_no,
        term,
        aborted: false,
        source: 0,
    }
}

/// Item `item` at `position`, written by a primary of `term`.
fn item(position: i32, item: &Item<'_>, term: i64) -> BulkItemRequest {
    let (request, op_type, response, failure) = match *item {
        Item::Index(id, seq, version) => (
            DocWriteRequest::Index(index_request(id)),
            0,
            Some(written(ResponseKind::Index, id, (seq, version), (0, term))),
            None,
        ),
        Item::Delete(id, seq, version) => (
            DocWriteRequest::Delete(delete_request(id)),
            3,
            Some(written(ResponseKind::Delete, id, (seq, version), (2, term))),
            None,
        ),
        Item::RoutedDelete(id, routing, seq, version) => (
            DocWriteRequest::Delete(DeleteRequest {
                routing: Some(routing.into()),
                ..delete_request(id)
            }),
            3,
            Some(written(ResponseKind::Delete, id, (seq, version), (2, term))),
            None,
        ),
        Item::Media(id, seq, media) => (
            DocWriteRequest::Index(IndexRequest {
                content_type: Some(media.into()),
                ..index_request(id)
            }),
            0,
            Some(written(ResponseKind::Index, id, (seq, 1), (0, term))),
            None,
        ),
        Item::Failed(id, seq) => (
            DocWriteRequest::Index(index_request(id)),
            0,
            None,
            Some(failure(id, seq, 1)),
        ),
        Item::FailedNoTerm(id, seq) => (
            DocWriteRequest::Index(index_request(id)),
            0,
            None,
            Some(failure(id, seq, 0)),
        ),
        Item::Unnumbered(id) => (
            DocWriteRequest::Index(index_request(id)),
            0,
            None,
            Some(failure(id, -2, 0)),
        ),
        Item::Noop(id) => (
            DocWriteRequest::Index(index_request(id)),
            2,
            Some(written(ResponseKind::Update, id, (3, 1), (4, term))),
            None,
        ),
    };
    BulkItemRequest {
        id: position,
        request,
        primary_response: Some(BulkItemResponse {
            id: position,
            op_type,
            response,
            failure,
        }),
    }
}

/// A bulk's replica phase holding `items`, refreshing as `refresh` asks.
pub(super) fn bulk_body(to: To<'_>, refresh: RefreshPolicy, items: &[Item<'_>]) -> Vec<u8> {
    let c = concrete(
        to,
        BulkShardRequest {
            header: full(),
            refresh,
            items: (0..)
                .zip(items)
                .map(|(i, it)| Some(item(i, it, to.primary_term)))
                .collect(),
        },
    );
    encode(|o| BulkShardRequest::write_concrete(&c, o))
}

/// A refresh's replica phase.
pub(super) fn refresh_body(to: To<'_>) -> Vec<u8> {
    let c = concrete(to, full());
    encode(|o| c.write(o, |h, o| h.write(o)))
}

/// A flush's `ShardFlushRequest` after its replication fields.
fn flush_fields(o: &mut Output<'_>, force: bool) -> Result<(), oss_stock_wire::Error> {
    TaskId::EMPTY.write(o)?;
    o.string_array(&[INDEX])?;
    o.vint(1)?;
    o.vint(0)?;
    o.vint(0)?;
    o.bool(force)?;
    o.bool(true)?;
    Ok(())
}

/// A refresh's shard request, as a coordinator sends it to the primary.
pub(super) fn shard_refresh_body() -> Vec<u8> {
    encode(|o| full().write(o))
}

/// A flush's shard request, as a coordinator sends it to the primary.
pub(super) fn shard_flush_body(force: bool) -> Vec<u8> {
    encode(|o| {
        full().write(o)?;
        flush_fields(o, force)
    })
}

/// A flush's replica phase.
pub(super) fn flush_body(to: To<'_>, force: bool) -> Vec<u8> {
    let c = concrete(to, full());
    encode(|o| {
        c.write(o, |h, o: &mut Output<'_>| {
            h.write(o)?;
            flush_fields(o, force)
        })
    })
}

/// A resync's replica phase: `operations`, then the earlier terms'
/// operations above `trim_above_seq_no` trimmed.
pub(super) fn resync_body(
    to: To<'_>,
    trim_above_seq_no: i64,
    operations: Vec<oss_stock_wire::replication::Operation>,
) -> Vec<u8> {
    let c = concrete(
        to,
        ResyncReplicationRequest {
            header: full(),
            refresh: RefreshPolicy::None,
            trim_above_seq_no,
            max_seen_auto_id_timestamp: -1,
            operations,
        },
    );
    encode(|o| c.write(o, |r, o| r.write(o)))
}

/// A shard bulk as a coordinator sends it to the primary, indexing `ids`.
pub(super) fn shard_bulk_body(ids: &[&str]) -> Vec<u8> {
    encode(|o| shard_bulk(ids).write(o))
}

/// The primary phase of a shard bulk indexing `ids`, sent to `to`.
pub(super) fn primary_bulk_body(to: To<'_>, ids: &[&str]) -> Vec<u8> {
    let c = Concrete {
        replica: None,
        ..concrete(to, shard_bulk(ids))
    };
    encode(|o| BulkShardRequest::write_concrete(&c, o))
}

fn shard_bulk(ids: &[&str]) -> BulkShardRequest {
    BulkShardRequest {
        header: full(),
        refresh: RefreshPolicy::None,
        items: (0..)
            .zip(ids)
            .map(|(i, id)| {
                Some(BulkItemRequest {
                    id: i,
                    request: DocWriteRequest::Index(index_request(id)),
                    primary_response: None,
                })
            })
            .collect(),
    }
}

/// What the network does with a replica phase.
pub(super) enum Replica {
    /// The replica member's handlers take it.
    Takes(Handlers),
    /// It fails with this.
    Fails(RemoteException),
    /// It fails with this as many times as the count says, then the
    /// replica member's handlers take it.
    FailsThen(Mutex<usize>, RemoteException, Handlers),
}

/// The primary's network: replica phases to the replica, shard failures to
/// a manager that takes them unless `refuses`.
pub(super) struct Network {
    replica: Replica,
    refuses: bool,
    sent: Mutex<Vec<(String, &'static str, Vec<u8>)>>,
}

impl Network {
    pub(super) fn new(replica: Replica, refuses: bool) -> Arc<Self> {
        Arc::new(Self {
            replica,
            refuses,
            sent: Mutex::default(),
        })
    }

    pub(super) fn sent(&self, action: &str) -> Vec<(String, Vec<u8>)> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, a, _)| *a == action)
            .map(|(to, _, body)| (to.clone(), body.clone()))
            .collect()
    }
}

impl PeerCall for Network {
    fn call(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        _: Instant,
    ) -> Result<Vec<u8>, CallError> {
        self.sent
            .lock()
            .unwrap()
            .push((to.id.clone(), action, body.to_vec()));
        match action {
            actions::FAILURE if self.refuses => Err(CallError::Refused),
            actions::FAILURE => Ok(Vec::new()),
            _ => match &self.replica {
                Replica::Takes(handlers) => call(handlers, action, body).map_err(CallError::Remote),
                Replica::Fails(e) => Err(CallError::Remote(e.clone())),
                Replica::FailsThen(left, e, handlers) => {
                    let mut left = left.lock().unwrap();
                    if *left == 0 {
                        drop(left);
                        call(handlers, action, body).map_err(CallError::Remote)
                    } else {
                        *left = left.saturating_sub(1);
                        Err(CallError::Remote(e.clone()))
                    }
                }
            },
        }
    }
}

/// The shard actions' view of a node holding the primary `a0`.
pub(super) struct Lead(pub(super) Arc<StockShards>);

impl Shards for Lead {
    fn copy(&self, _: &oss_stock_wire::shard::ShardId) -> Option<Copy> {
        Some(Copy {
            allocation_id: "a0".into(),
            primary: true,
            primary_term: 1,
        })
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.0.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.0.get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.0.search(ask)
    }

    fn refresh(&self, shard: &oss_stock_wire::shard::ShardId) -> Result<(), RemoteException> {
        self.0.refresh(shard)
    }
}
