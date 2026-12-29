//! What the replica recovery tests share: a primary in memory driven by `oss-stock-engine`'s
//! recovery source over a primary in memory, its requests sent to the
//! member's target handlers as a Java primary sends them over the wire.
#![allow(
    clippy::arithmetic_side_effects,
    reason = "test counters and deadlines"
)]

use oss_stock_engine::engine::Schema;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lucene_store::ByteBuffersDirectory;
use oss_doc::mapping::Mapping;
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::recovery::{RecoverySource, SourceLimits, TargetLease, TargetStart};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};
use oss_stock_wire::bulk::ReplicaResponse;
use oss_stock_wire::recovery::actions::{
    CLEAN_FILES, FILE_CHUNK, FILES_INFO, FINALIZE, HANDOFF_PRIMARY_CONTEXT, PREPARE_TRANSLOG,
    TRANSLOG_OPS,
};
use oss_stock_wire::recovery::{
    CleanFilesRequest, FileChunkRequest, FilesInfoRequest, FinalizeRecoveryRequest,
    PrepareForTranslogRequest, RecoveryHeader, StartRecoveryRequest, TranslogOperationsRequest,
    TranslogOperationsResponse,
};
use oss_stock_wire::replication::RetentionLeases;
use oss_stock_wire::replication::actions::GLOBAL_CHECKPOINT_SYNC_REPLICA;
use oss_stock_wire::shard::{Index, ShardId};
use oss_testkit::TempDir;
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::frame::VariableHeader;
use oss_transport::node::DiscoveryNode;
use oss_transport::server::{Handlers, Request};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;
use oss_writer::index::Expect;

use super::super::committed::Committed;
use super::super::data_plane::{Assigned, Engine, INDEX, Prepared, routing, test_state};
use super::super::placement::UUID;
use super::super::shard_actions::Copy;
use super::peers::PeerCall;
use super::recovery::{Recoveries, StartCall};
use super::replica_support::sync_body;
use super::{StockShards, add_handlers};
use crate::writer::GrowthGate;

pub(super) const LOCAL: &str = "rust-1";

pub(super) struct Open;

impl GrowthGate for Open {
    fn held(&self, _: &str, _: &str, addition: &Mapping) -> Option<Arc<Mapping>> {
        Some(Arc::new(addition.clone()))
    }
}

/// A primary in memory that answers start requests by driving a recovery
/// through the member's target handlers.
pub(super) struct Primary {
    pub(super) dir: &'static ByteBuffersDirectory,
    pub(super) shard: Mutex<LocalShard<'static>>,
    pub(super) handlers: Mutex<Option<Handlers>>,
    /// Failures answered before a start runs, first first.
    pub(super) failures: Mutex<VecDeque<CallError>>,
    /// Each start request, and whether its recovery was sequence-number
    /// based.
    pub(super) starts: Mutex<Vec<(StartRecoveryRequest, bool)>>,
    /// Whether each request is sent twice under one request number.
    pub(super) repeat: bool,
    /// Replica phases sent once the copy is tracked, after a checkpoint
    /// sync.
    pub(super) while_recovering: Mutex<Vec<(&'static str, Vec<u8>)>>,
    /// The copy's answers to the sync, then to each of those.
    pub(super) answered_while_recovering: Mutex<Vec<ReplicaResponse>>,
    /// A primary relocation's handoff body, from the request, the target's
    /// last local checkpoint and the primary's global checkpoint, sent
    /// after the finalize.
    pub(super) handoff: Mutex<Option<Handoff>>,
    /// A failure answered once a start has run, as a lost connection.
    pub(super) fail_after: Mutex<Option<CallError>>,
}

/// Builds a handoff body: see [`Primary::handoff`].
pub(super) type Handoff = fn(&StartRecoveryRequest, i64, i64) -> Vec<u8>;

impl Primary {
    pub(super) fn new(docs: usize, repeat: bool) -> Arc<Self> {
        let dir: &'static ByteBuffersDirectory = Box::leak(Box::new(ByteBuffersDirectory::new()));
        let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
        let shard = LocalShard::create(
            dir,
            disk,
            Schema::new(Arc::new(Mapping::default())),
            1,
            Box::new(|| 0),
        )
        .unwrap();
        let primary = Arc::new(Self {
            dir,
            shard: Mutex::new(shard),
            handlers: Mutex::default(),
            failures: Mutex::default(),
            starts: Mutex::default(),
            repeat,
            while_recovering: Mutex::default(),
            answered_while_recovering: Mutex::default(),
            handoff: Mutex::default(),
            fail_after: Mutex::default(),
        });
        primary.write("a", docs);
        primary
    }

    /// Indexes `n` documents, flushing the first half into a commit.
    pub(super) fn write(&self, prefix: &str, n: usize) {
        self.write_flushing(prefix, n, true);
    }

    /// Indexes `n` documents, the first half flushed when `flush`.
    pub(super) fn write_flushing(&self, prefix: &str, n: usize, flush: bool) {
        let mut shard = self.shard.lock().unwrap();
        for i in 0..n {
            shard
                .index(
                    &format!("{prefix}{i}"),
                    format!(r#"{{"n":{i}}}"#).as_bytes(),
                    None,
                    false,
                    &Expect::default(),
                )
                .unwrap();
            let max = shard.seq_no_stats().max_seq_no;
            shard.set_global_checkpoint(max);
            if flush && i + 1 == n / 2 {
                shard.flush(true).unwrap();
            }
        }
    }

    fn send(&self, action: &str, body: &[u8]) -> Result<Vec<u8>, CallError> {
        let times = if self.repeat { 2 } else { 1 };
        let mut answer = Vec::new();
        for _ in 0..times {
            answer = call(
                self.handlers.lock().unwrap().as_ref().unwrap(),
                action,
                body,
            )
            .map_err(CallError::Remote)?;
        }
        Ok(answer)
    }

    fn run(&self, start: &StartRecoveryRequest) -> Result<bool, CallError> {
        let failed = |e: oss_stock_engine::engine::EngineError| {
            CallError::Remote(remote(14, &e.to_string()))
        };
        let mut shard = self.shard.lock().unwrap();
        let mut source = RecoverySource::start(
            &mut shard,
            self.dir,
            TargetStart {
                metadata: &start.metadata,
                starting_seq_no: start.starting_seq_no,
            },
            TargetLease::NotUsed,
            SourceLimits::default(),
        )
        .map_err(failed)?;
        let seq_no_based = source.files_info().is_none();
        // Java numbers a recovery's requests from 0.
        let mut seq = -1;
        let mut header = || {
            seq += 1;
            RecoveryHeader {
                parent: TaskId::EMPTY,
                request_seq_no: seq,
            }
        };
        let (id, shard_id) = (start.recovery_id, start.shard.clone());
        let ops_total = source.total_translog_ops();
        if let Some(info) = source.files_info().cloned() {
            let request = FilesInfoRequest {
                header: header(),
                recovery_id: id,
                shard: shard_id.clone(),
                file_names: info.names,
                file_sizes: info.sizes,
                existing_file_names: info.existing_names,
                existing_file_sizes: info.existing_sizes,
                total_translog_ops: ops_total,
            };
            self.send(FILES_INFO, &encode(|o| request.write(o)))?;
            while let Some(chunk) = source
                .next_file_chunk(&mut shard, self.dir)
                .map_err(failed)?
            {
                let request = FileChunkRequest {
                    header: header(),
                    recovery_id: id,
                    shard: shard_id.clone(),
                    name: chunk.md.name.clone(),
                    position: i64::try_from(chunk.position).unwrap(),
                    length: chunk.md.length,
                    checksum: chunk.md.checksum.clone(),
                    content: chunk.content,
                    written_by: chunk.md.written_by.clone(),
                    last_chunk: chunk.last,
                    total_translog_ops: ops_total,
                    source_throttle_nanos: 0,
                };
                self.send(FILE_CHUNK, &encode(|o| request.write(o)))?;
                source.file_chunk_done();
            }
            let request = CleanFilesRequest {
                header: header(),
                recovery_id: id,
                shard: shard_id.clone(),
                snapshot: source.source_metadata().unwrap().clone(),
                total_translog_ops: ops_total,
                global_checkpoint: shard.seq_no_stats().global_checkpoint,
            };
            self.send(CLEAN_FILES, &encode(|o| request.write(o)))?;
        }
        let request = PrepareForTranslogRequest {
            header: header(),
            recovery_id: id,
            shard: shard_id.clone(),
            total_translog_ops: ops_total,
        };
        self.send(PREPARE_TRANSLOG, &encode(|o| request.write(o)))?;
        // Tracked from here: a checkpoint sync reaches the copy, at the
        // primary's checkpoint, past the copy's own.
        let sync = sync_body(
            GLOBAL_CHECKPOINT_SYNC_REPLICA,
            &start.target_allocation_id,
            1,
            shard.seq_no_stats().global_checkpoint,
        );
        let more = self.while_recovering.lock().unwrap().clone();
        for (action, body) in [(GLOBAL_CHECKPOINT_SYNC_REPLICA, sync)]
            .into_iter()
            .chain(more)
        {
            let answer = self.send(action, &body)?;
            let answer = ReplicaResponse::read(&mut Input::new(&answer)).unwrap();
            self.answered_while_recovering.lock().unwrap().push(answer);
        }
        source.start_phase2(&mut shard).map_err(failed)?;
        let mut target_checkpoint = shard.seq_no_stats().local_checkpoint;
        while let Some(batch) = source.next_ops().map_err(failed)? {
            let request = TranslogOperationsRequest {
                header: header(),
                recovery_id: id,
                shard: shard_id.clone(),
                operations: batch
                    .operations
                    .into_iter()
                    .map(super::primary_source::wire)
                    .collect(),
                total_translog_ops: batch.total_operations,
                max_seen_auto_id_timestamp: batch.max_seen_auto_id_timestamp,
                max_seq_no_of_updates_or_deletes: batch.max_seq_no_of_updates_or_deletes,
                retention_leases: RetentionLeases {
                    primary_term: 1,
                    version: 0,
                    leases: Vec::new(),
                },
                mapping_version: 0,
            };
            let answer = self.send(TRANSLOG_OPS, &encode(|o| request.write(o)))?;
            let lcp = TranslogOperationsResponse::read(&mut Input::new(&answer))
                .unwrap()
                .local_checkpoint;
            target_checkpoint = lcp;
            source.ops_done(lcp).map_err(failed)?;
        }
        let request = FinalizeRecoveryRequest {
            header: header(),
            recovery_id: id,
            shard: shard_id,
            global_checkpoint: shard.seq_no_stats().global_checkpoint,
            trim_above_seq_no: source.trim_above_seq_no(),
        };
        self.send(FINALIZE, &encode(|o| request.write(o)))?;
        let stats = shard.seq_no_stats();
        let handoff = *self.handoff.lock().unwrap();
        if let Some(body) = handoff.filter(|_| start.primary_relocation) {
            let body = body(start, target_checkpoint, stats.global_checkpoint);
            self.send(HANDOFF_PRIMARY_CONTEXT, &body)?;
        }
        source.finish(&mut shard).map_err(failed)?;
        Ok(seq_no_based)
    }
}

/// The primary calls no copy of its own: it is not one held here.
impl PeerCall for Primary {
    fn call(
        &self,
        _: &DiscoveryNode,
        _: &'static str,
        _: &[u8],
        _: Instant,
    ) -> Result<Vec<u8>, CallError> {
        Err(CallError::Unreached)
    }
}

impl StartCall for Primary {
    fn start(
        &self,
        _: &DiscoveryNode,
        request: &StartRecoveryRequest,
        _: &dyn Fn() -> bool,
    ) -> Result<(), CallError> {
        if let Some(failure) = self.failures.lock().unwrap().pop_front() {
            self.starts.lock().unwrap().push((request.clone(), false));
            return Err(failure);
        }
        let seq_no_based = self.run(request)?;
        self.starts
            .lock()
            .unwrap()
            .push((request.clone(), seq_no_based));
        self.fail_after.lock().unwrap().take().map_or(Ok(()), Err)
    }
}

pub(super) fn encode(
    write: impl FnOnce(&mut Output<'_>) -> Result<(), oss_stock_wire::Error>,
) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 64 << 20)).unwrap();
    buf
}

pub(super) fn call(
    handlers: &Handlers,
    action: &str,
    body: &[u8],
) -> Result<Vec<u8>, RemoteException> {
    let handler = handlers.get(action).expect("a handler");
    let variable = VariableHeader::default();
    let request = Request {
        action,
        variable: &variable,
        message: body,
        version: WireVersion::SHELL,
    };
    let mut buf = Vec::new();
    handler.handle(&request, &mut Output::new(&mut buf, 1 << 20))?;
    Ok(buf)
}

pub(super) fn remote(id: i32, message: &str) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::Jdk(id)),
        message: Some(message.to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

pub(super) fn opensearch(id: i32) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(id)),
        message: Some(format!("failure {id}")),
        complete: true,
        ..RemoteException::default()
    }
}

pub(super) fn uuid() -> String {
    test_state(1, LOCAL, &[])
        .metadata
        .indices
        .get(INDEX)
        .unwrap()
        .settings
        .get(UUID)
        .unwrap()
        .to_owned()
}

pub(super) fn shard() -> ShardId {
    ShardId {
        index: Index {
            name: INDEX.into(),
            uuid: uuid(),
        },
        id: 0,
    }
}

/// A state with the replica `replica` initializing here, and the started
/// primary on the Java manager.
pub(super) fn state_with(replica: Option<&str>) -> ClusterState {
    let placed: Vec<(i32, bool, u8, &str)> = replica
        .map(|id| (0, false, state::INITIALIZING, id))
        .into_iter()
        .collect();
    let mut state = test_state(1, LOCAL, &placed);
    let manager = state.nodes.cluster_manager.clone().unwrap();
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    table.shards.retain(|c| !c.primary);
    table
        .shards
        .push(routing(&manager, true, state::STARTED, "p0"));
    index.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

pub(super) fn assigned(allocation_id: &str) -> Assigned {
    Assigned {
        shard: shard(),
        copy: Copy {
            allocation_id: allocation_id.into(),
            primary: false,
            primary_term: 1,
        },
        initializing: true,
        relocation_target: false,
        recovery: "peer recovery",
        closed: false,
    }
}

/// A member holding stock shards under `root`, its recoveries asking
/// `primary`, which sends to its handlers; the state it applied.
pub(super) fn member(
    root: &TempDir,
    primary: &Arc<Primary>,
    state: ClusterState,
) -> (Arc<StockShards>, Arc<Committed>, Handlers) {
    member_gated(root, primary, state, Arc::new(Open))
}

/// [`member`], its primaries' new fields held at `gate`.
pub(super) fn member_gated(
    root: &TempDir,
    primary: &Arc<Primary>,
    state: ClusterState,
    gate: Arc<dyn GrowthGate>,
) -> (Arc<StockShards>, Arc<Committed>, Handlers) {
    let committed = Arc::new(Committed::default());
    committed.applied(Arc::new(state));
    let recoveries = Arc::new(Recoveries::new(
        Arc::clone(&committed),
        LOCAL.into(),
        (
            Arc::clone(primary) as Arc<dyn StartCall>,
            Arc::clone(primary) as Arc<dyn PeerCall>,
        ),
    ));
    let stock = Arc::new(StockShards::new(
        root.path().join("stock"),
        LOCAL.into(),
        gate,
        recoveries,
    ));
    let mut handlers = Handlers::new();
    add_handlers(&mut handlers, Some(&stock));
    *primary.handlers.lock().unwrap() = Some(handlers.clone());
    (stock, committed, handlers)
}

/// Asks `prepare` as the data plane does until it is no longer pending.
pub(super) fn settle(stock: &StockShards, state: &ClusterState, copy: &Assigned) -> Prepared {
    let by = Instant::now() + Duration::from_secs(30);
    loop {
        match stock.prepare(state, copy) {
            Prepared::Pending if Instant::now() < by => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}
