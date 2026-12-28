//! The peer recovery and replicated sync codecs against what stock 3.10.0's
//! own classes wrote (`tests/fixtures/recovery.txt`, recorded by
//! `RecoveryRecordings.java`). Every row is read and written back byte for
//! byte; the messages a Rust node sends are also built here from values and
//! must come out as Java wrote them.

// ARITH: indexes into fixture rows; an overflow panics the test in a debug
// build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

use oss_stock_wire::Error;
use oss_stock_wire::bulk::{Concrete, RefreshPolicy, ReplicaCheckpoints};
use oss_stock_wire::gateway::RetentionLease;
use oss_stock_wire::recovery::{
    self, CheckpointState, CleanFilesRequest, FileChunkRequest, FilesInfoRequest,
    FinalizeRecoveryRequest, HandoffPrimaryContextRequest, PrepareForTranslogRequest, RawRouting,
    RecoveryHeader, RecoveryResponse, ReestablishRecoveryRequest, StartRecoveryRequest,
    TranslogOperationsRequest, TranslogOperationsResponse,
};
use oss_stock_wire::replication::{
    self as replication, DeleteOp, GlobalCheckpointSyncRequest, IndexOp, NoOp, Operation,
    ReplicationResponse, ResyncReplicationRequest, RetentionLeaseBackgroundSyncRequest,
    RetentionLeaseSyncRequest, RetentionLeases, read_bare, read_concrete,
};
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::stream::{Input, Output, TaskId};

const MAX: usize = 1 << 20;

fn rows() -> impl Iterator<Item = (&'static str, &'static str, Vec<u8>)> {
    include_str!("fixtures/recovery.txt").lines().map(|line| {
        let mut parts = line.split('\t');
        let kind = parts.next().unwrap();
        let desc = parts.next().unwrap();
        let hex = parts.next().unwrap();
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        (kind, desc, bytes)
    })
}

fn row(kind: &str, desc: &str) -> Vec<u8> {
    rows()
        .find(|(k, d, _)| *k == kind && *d == desc)
        .unwrap_or_else(|| panic!("no row {kind} {desc}"))
        .2
}

fn written(write: impl FnOnce(&mut Output<'_>) -> Result<(), Error>) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, MAX)).unwrap();
    buf
}

/// Reads `bytes` as a message of `kind`, checks nothing is left and that
/// it writes back to the same bytes.
fn round_trip(kind: &str, bytes: &[u8]) -> Result<(), Error> {
    let mut input = Input::new(bytes);
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, MAX);
    match kind {
        "start" => StartRecoveryRequest::read(&mut input)?.write(&mut out)?,
        "reestablish" => ReestablishRecoveryRequest::read(&mut input)?.write(&mut out)?,
        "response" => RecoveryResponse::read(&mut input)?.write(&mut out)?,
        "files_info" => FilesInfoRequest::read(&mut input)?.write(&mut out)?,
        "file_chunk" => FileChunkRequest::read(&mut input)?.write(&mut out)?,
        "clean_files" => CleanFilesRequest::read(&mut input)?.write(&mut out)?,
        "prepare_translog" => PrepareForTranslogRequest::read(&mut input)?.write(&mut out)?,
        "translog_ops" => TranslogOperationsRequest::read(&mut input)?.write(&mut out)?,
        "translog_ops_response" => {
            TranslogOperationsResponse::read(&mut input)?.write(&mut out)?;
        }
        "finalize" => FinalizeRecoveryRequest::read(&mut input)?.write(&mut out)?,
        "handoff" => HandoffPrimaryContextRequest::read(&mut input, RawRouting::read)?
            .write(&mut out, RawRouting::write)?,
        "checkpoint_sync" => {
            read_bare(&mut input, GlobalCheckpointSyncRequest::read)?.write(&mut out)?;
        }
        "checkpoint_sync_replica" => {
            read_concrete(&mut input, true, GlobalCheckpointSyncRequest::read)?
                .write(&mut out, GlobalCheckpointSyncRequest::write)?;
        }
        "lease_sync" => {
            read_bare(&mut input, RetentionLeaseSyncRequest::read)?.write(&mut out)?;
        }
        "lease_background_sync" => {
            read_bare(&mut input, RetentionLeaseBackgroundSyncRequest::read)?.write(&mut out)?;
        }
        "resync" => {
            read_bare(&mut input, ResyncReplicationRequest::read)?.write(&mut out)?;
        }
        "resync_replica" => read_concrete(&mut input, true, ResyncReplicationRequest::read)?
            .write(&mut out, ResyncReplicationRequest::write)?,
        "replication_response" => ReplicationResponse::read(&mut input)?.write(&mut out)?,
        other => panic!("no codec for {other}"),
    }
    assert_eq!(input.remaining(), 0, "{kind}: bytes left");
    assert_eq!(buf, bytes, "{kind}: re-encodes byte for byte");
    Ok(())
}

#[test]
fn every_recorded_row_decodes_and_re_encodes() {
    let mut count = 0;
    for (kind, desc, bytes) in rows() {
        round_trip(kind, &bytes).unwrap_or_else(|e| panic!("{kind} {desc}: {e}"));
        count += 1;
    }
    assert_eq!(count, 28);
}

#[test]
fn a_cut_row_is_refused_not_misread() {
    for (kind, desc, bytes) in rows() {
        // A raw routing table takes whatever is left: only a cut before it
        // is seen; the cluster state crate's reader sees the rest.
        let end = if kind == "handoff" {
            let read =
                HandoffPrimaryContextRequest::read(&mut Input::new(&bytes), RawRouting::read)
                    .unwrap();
            bytes.len() - read.context.routing.0.len()
        } else {
            bytes.len()
        };
        for len in 0..end {
            assert!(
                round_trip(kind, &bytes[..len]).is_err(),
                "{kind} {desc}: {len} of {} bytes read whole",
                bytes.len()
            );
        }
    }
}

fn shard(id: i32) -> ShardId {
    ShardId {
        index: Index {
            name: "logs".into(),
            uuid: "bG9ncy11dWlkLTAwMDE".into(),
        },
        id,
    }
}

fn header(request_seq_no: i64) -> RecoveryHeader {
    RecoveryHeader {
        parent: TaskId::EMPTY,
        request_seq_no,
    }
}

fn operations() -> Vec<Operation> {
    vec![
        Operation::Index(IndexOp {
            id: "1".into(),
            source: br#"{"a":1}"#.to_vec(),
            routing: None,
            version: 2,
            auto_generated_id_timestamp: -1,
            seq_no: 40,
            primary_term: 3,
        }),
        Operation::Index(IndexOp {
            id: "x9".into(),
            source: "{\"b\":\"\u{e9}\"}".as_bytes().to_vec(),
            routing: Some("r1".into()),
            version: 1,
            auto_generated_id_timestamp: 1_766_620_800_000,
            seq_no: 41,
            primary_term: 3,
        }),
        Operation::Delete(DeleteOp {
            id: "1".into(),
            version: 3,
            seq_no: 42,
            primary_term: 3,
            routing: Some("r1".into()),
        }),
        Operation::Delete(DeleteOp {
            id: "2".into(),
            version: 1,
            seq_no: 43,
            primary_term: 3,
            routing: None,
        }),
        Operation::NoOp(NoOp {
            seq_no: 44,
            primary_term: 3,
            reason: "filling gaps".into(),
        }),
    ]
}

fn leases() -> RetentionLeases {
    RetentionLeases {
        primary_term: 3,
        version: 7,
        leases: vec![
            RetentionLease {
                id: "peer_recovery/node-a".into(),
                retaining_sequence_number: 42,
                timestamp: 1_766_620_800_000,
                source: "peer recovery".into(),
            },
            RetentionLease {
                id: "replication".into(),
                retaining_sequence_number: 0,
                timestamp: 0,
                source: "ccr".into(),
            },
        ],
    }
}

/// The messages a Rust source sends a Java target, built from values.
#[test]
fn what_a_rust_source_sends_is_what_java_writes() {
    let files = FilesInfoRequest {
        header: header(0),
        recovery_id: 1,
        shard: shard(0),
        file_names: vec!["_0.cfs".into(), "segments_3".into()],
        file_sizes: vec![4096, 312],
        existing_file_names: vec!["_0.si".into()],
        existing_file_sizes: vec![380],
        total_translog_ops: 5,
    };
    assert_eq!(written(|o| files.write(o)), row("files_info", "plain"));

    let chunk = FileChunkRequest {
        header: header(2),
        recovery_id: 1,
        shard: shard(0),
        name: "segments_3".into(),
        position: 300,
        length: 312,
        checksum: "9abc".into(),
        content: vec![0; 12],
        written_by: "10.0.0".into(),
        last_chunk: true,
        total_translog_ops: 5,
        source_throttle_nanos: 1_500_000,
    };
    assert_eq!(written(|o| chunk.write(o)), row("file_chunk", "last"));

    let prepare = PrepareForTranslogRequest {
        header: header(4),
        recovery_id: 1,
        shard: shard(0),
        total_translog_ops: 5,
    };
    assert_eq!(
        written(|o| prepare.write(o)),
        row("prepare_translog", "plain")
    );

    let ops = TranslogOperationsRequest {
        header: header(5),
        recovery_id: 1,
        shard: shard(0),
        operations: operations(),
        total_translog_ops: 5,
        max_seen_auto_id_timestamp: 1_766_620_800_000,
        max_seq_no_of_updates_or_deletes: 43,
        retention_leases: leases(),
        mapping_version: 4,
    };
    assert_eq!(written(|o| ops.write(o)), row("translog_ops", "every_kind"));

    let finalize = FinalizeRecoveryRequest {
        header: header(6),
        recovery_id: 1,
        shard: shard(0),
        global_checkpoint: 44,
        trim_above_seq_no: -2,
    };
    assert_eq!(written(|o| finalize.write(o)), row("finalize", "plain"));

    let response = RecoveryResponse {
        phase1_file_names: vec!["_0.cfs".into(), "segments_3".into()],
        phase1_file_sizes: vec![4096, 312],
        phase1_existing_file_names: vec!["_0.si".into()],
        phase1_existing_file_sizes: vec![380],
        phase1_total_size: 4788,
        phase1_existing_total_size: 380,
        phase1_time_millis: 12,
        phase1_throttling_wait_millis: 0,
        start_time_millis: 3,
        phase2_operations: 5,
        phase2_time_millis: 9,
    };
    assert_eq!(
        written(|o| response.write(o)),
        row("response", "files_and_ops")
    );
    assert_eq!(
        written(|o| RecoveryResponse::default().write(o)),
        row("response", "empty")
    );
}

/// The answers and syncs a Rust copy sends, built from values.
#[test]
fn what_a_rust_copy_answers_is_what_java_writes() {
    let done = TranslogOperationsResponse {
        local_checkpoint: 44,
    };
    assert_eq!(
        written(|o| done.write(o)),
        row("translog_ops_response", "plain")
    );

    let resync = read_concrete(
        &mut Input::new(&row("resync_replica", "every_kind")),
        true,
        ResyncReplicationRequest::read,
    )
    .unwrap();
    assert_eq!(resync.request.operations, operations());
    assert_eq!(resync.request.trim_above_seq_no, 44);
    assert_eq!(resync.request.refresh, RefreshPolicy::None);
    assert_eq!(
        resync,
        Concrete {
            target_allocation_id: "YWxsb2MtMDAwMg".into(),
            primary_term: 4,
            replica: Some(ReplicaCheckpoints {
                global_checkpoint: 44,
                max_seq_no_of_updates_or_deletes: 43,
            }),
            request: resync.request.clone(),
        }
    );
    let none = ResyncReplicationRequest::read(&mut Input::new(&row("resync", "none"))).unwrap();
    assert_eq!(none.refresh, RefreshPolicy::Immediate);
    assert!(none.operations.is_empty());

    let sync =
        RetentionLeaseSyncRequest::read(&mut Input::new(&row("lease_sync", "plain"))).unwrap();
    assert_eq!(sync.leases, leases());
    let background = RetentionLeaseBackgroundSyncRequest::read(&mut Input::new(&row(
        "lease_background_sync",
        "plain",
    )))
    .unwrap();
    assert_eq!(background.leases, leases());
    assert_eq!(
        background.header.parent,
        TaskId {
            task: Some(("bWFuYWdlci0wMDAwMDAwMQ".into(), 42))
        }
    );
    let response =
        ReplicationResponse::read(&mut Input::new(&row("replication_response", "a_failure")))
            .unwrap();
    assert_eq!(
        (response.shard_info.total, response.shard_info.successful),
        (3, 2)
    );
    assert_eq!(
        response.shard_info.failures[0].status,
        "INTERNAL_SERVER_ERROR"
    );
}

#[test]
fn a_start_names_its_nodes_and_files() {
    let start = StartRecoveryRequest::read(&mut Input::new(&row("start", "relocation_with_files")))
        .unwrap();
    assert!(start.primary_relocation);
    assert_eq!(start.recovery_id, 1 << 40);
    assert_eq!(start.starting_seq_no, 42);
    assert_eq!(start.source_node.name, "node-a");
    assert_eq!(start.target_node.name, "node-b");
    assert_eq!(start.metadata.num_docs, 42);
    let mut names: Vec<_> = start
        .metadata
        .files
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["_0.cfs", "segments_3"]);
    let empty = StartRecoveryRequest::read(&mut Input::new(&row("start", "empty_store"))).unwrap();
    assert!(empty.metadata.files.is_empty());
    assert_eq!(empty.starting_seq_no, -2);
    let again =
        ReestablishRecoveryRequest::read(&mut Input::new(&row("reestablish", "plain"))).unwrap();
    assert_eq!((again.recovery_id, again.shard.id), (7, 1));
}

#[test]
fn a_handoff_carries_each_copy_s_checkpoints() {
    let handoff = HandoffPrimaryContextRequest::read(
        &mut Input::new(&row("handoff", "relocation")),
        RawRouting::read,
    )
    .unwrap();
    assert_eq!(handoff.recovery_id, 2);
    assert_eq!(handoff.context.cluster_state_version, 17);
    let mut states: Vec<_> = handoff
        .context
        .checkpoints
        .iter()
        .map(|(_, s)| *s)
        .collect();
    states.sort_unstable_by_key(|s| s.local_checkpoint);
    assert_eq!(
        states,
        [
            CheckpointState {
                local_checkpoint: -1,
                global_checkpoint: -2,
                in_sync: false,
                tracked: true,
                replicated: false,
            },
            CheckpointState {
                local_checkpoint: 43,
                global_checkpoint: 44,
                in_sync: true,
                tracked: true,
                replicated: true,
            },
            CheckpointState {
                local_checkpoint: 44,
                global_checkpoint: 44,
                in_sync: true,
                tracked: true,
                replicated: true,
            },
        ]
    );
    // The routing table starts with its index, as `IndexShardRoutingTable.Builder.writeTo`.
    let mut routing = Input::new(&handoff.context.routing.0);
    assert_eq!(Index::read(&mut routing).unwrap(), shard(0).index);
}

#[test]
fn recovery_actions_outside_the_port_are_refused_by_name() {
    for action in recovery::actions::ALL {
        assert_eq!(recovery::action(action).unwrap(), action);
    }
    let segrep = "internal:index/shard/replication/get_segment_files";
    assert_eq!(
        recovery::action(segrep).unwrap_err(),
        Error::unsupported("a recovery action", segrep)
    );
}

#[test]
fn sync_actions_outside_the_port_are_refused_by_name() {
    for action in replication::actions::ALL {
        assert_eq!(replication::action(action).unwrap(), action);
    }
    assert_eq!(
        replication::action("indices:admin/seq_no/global_checkpoint_sync[p]").unwrap(),
        replication::actions::GLOBAL_CHECKPOINT_SYNC_PRIMARY
    );
    let other = "indices:admin/seq_no/add_retention_lease";
    assert_eq!(
        replication::action(other).unwrap_err(),
        Error::unsupported("a replicated sync action", other)
    );
    // A request read on its own with bytes after it is refused.
    let mut bytes = row("checkpoint_sync", "plain");
    bytes.push(0);
    assert!(read_bare(&mut Input::new(&bytes), GlobalCheckpointSyncRequest::read).is_err());
}
