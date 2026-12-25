//! The shard lifecycle codecs against what stock 3.10.0's own classes wrote
//! (`tests/fixtures/shard-lifecycle.txt`, recorded by
//! `ShardLifecycleRecordings.java`), and against the shard started reports
//! and store listings a real 3.10.0 cluster sent (`fixtures/stock-3.10.0`).
//! Every row is read and written back byte for byte; the rows a Rust node
//! writes itself (its reports and its answers without a Java exception) are
//! also built here from values and must come out the same.

// ARITH: indexes into fixture rows; an overflow panics the test in a debug
// build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

use std::net::{IpAddr, Ipv4Addr};

use oss_stock_wire::Error;
use oss_stock_wire::cluster_shard::{
    self, FailedShardEntry, StartedShardEntry, actions as shard_actions,
};
use oss_stock_wire::gateway::{
    BatchRequest, GatewayStartedShard, MetadataSnapshot, NodeGatewayStartedShards,
    NodeGatewayStartedShardsBatch, NodeStoreFilesMetadata, NodeStoreFilesMetadataBatch,
    ReplicationCheckpoint, RetentionLease, ShardRequest, StoreFileMetadata, StoreFilesEntry,
    StoreFilesMetadata, actions as gateway_actions,
};
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

mod live;

const MAX: usize = 1 << 20;

fn rows() -> impl Iterator<Item = (&'static str, &'static str, Vec<u8>)> {
    include_str!("../fixtures/shard-lifecycle.txt")
        .lines()
        .map(|line| {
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
        "started_entry" => StartedShardEntry::read(&mut input)?.write(&mut out)?,
        "failed_entry" => FailedShardEntry::read(&mut input)?.write(&mut out)?,
        "started_request" | "store_request" => ShardRequest::read(&mut input)?.write(&mut out)?,
        "started_batch_request" | "store_batch_request" => {
            BatchRequest::read(&mut input)?.write(&mut out)?;
        }
        "started_response" => NodeGatewayStartedShards::read(&mut input)?.write(&mut out)?,
        "started_batch_response" => {
            NodeGatewayStartedShardsBatch::read(&mut input)?.write(&mut out)?;
        }
        "store_response" => NodeStoreFilesMetadata::read(&mut input)?.write(&mut out)?,
        "store_batch_response" => {
            NodeStoreFilesMetadataBatch::read(&mut input)?.write(&mut out)?;
        }
        other => panic!("no codec for row kind {other}"),
    }
    assert_eq!(input.remaining(), 0, "{kind}: bytes left over");
    assert_eq!(buf, bytes, "{kind}: re-encodes byte for byte");
    Ok(())
}

/// The recorder's node, built here: a data node with the hybrid storage
/// attribute.
fn node() -> DiscoveryNode {
    DiscoveryNode {
        name: "rust-1".into(),
        id: "cnVzdC1tZW1iZXItMDAwMQ".into(),
        ephemeral_id: "ZXBoZW1lcmFsLTAwMDAwMQ".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 19310,
        },
        stream_address: None,
        attributes: vec![("oss_storage_hybrid".into(), "true".into())],
        roles: vec![NodeRole::data()],
        version: WireVersion::SHELL,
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

fn manager_task() -> TaskId {
    TaskId {
        task: Some(("bWFuYWdlci0wMDAwMDAwMQ".into(), 42)),
    }
}

fn segments_file() -> StoreFileMetadata {
    StoreFileMetadata {
        name: "segments_3".into(),
        length: 312,
        checksum: "9abc".into(),
        written_by: "10.0.0".into(),
        hash: vec![1, 2, 3],
    }
}

#[test]
fn every_recorded_row_decodes_and_re_encodes() {
    let mut count = 0;
    for (kind, desc, bytes) in rows() {
        round_trip(kind, &bytes).unwrap_or_else(|e| panic!("{kind} {desc}: {e}"));
        count += 1;
    }
    assert_eq!(count, 19, "every row the recorder writes");
}

#[test]
fn the_reports_a_rust_node_sends_are_what_java_writes() {
    let started = StartedShardEntry {
        parent: TaskId::EMPTY,
        shard: shard(0),
        allocation_id: "YWxsb2MtMDAwMQ".into(),
        primary_term: 1,
        message: "after new shard recovery".into(),
    };
    assert_eq!(
        written(|out| started.write(out)),
        row("started_entry", "plain")
    );
    let wide = StartedShardEntry {
        parent: manager_task(),
        shard: shard(300),
        allocation_id: "YWxsb2MtMDAwMg".into(),
        primary_term: 70_000,
        message: "master {x} marked shard as initializing".into(),
    };
    assert_eq!(
        written(|out| wide.write(out)),
        row("started_entry", "parent")
    );
    // A primary term past 2^31, where a vint would write other bytes.
    let large = StartedShardEntry {
        primary_term: 5_000_000_000,
        message: "after peer recovery".into(),
        ..started
    };
    assert_eq!(
        written(|out| large.write(out)),
        row("started_entry", "large_term")
    );
    let failed = FailedShardEntry {
        parent: TaskId::EMPTY,
        shard: shard(1),
        allocation_id: "YWxsb2MtMDAwMQ".into(),
        primary_term: 0,
        message: "shard failure, reason [open]".into(),
        failure: None,
        mark_as_stale: true,
    };
    assert_eq!(
        written(|out| failed.write(out)),
        row("failed_entry", "no_failure")
    );
    // A Rust failure is an OpenSearchException with no stack frames, which
    // Java writes the same way when it has none.
    let bare = FailedShardEntry {
        failure: Some(cluster_shard::failure("bucket unreachable")),
        message: "failed to open".into(),
        ..failed
    };
    assert_eq!(
        written(|out| bare.write(out)),
        row("failed_entry", "bare_failure")
    );
}

#[test]
fn a_java_failure_reads_with_its_message_and_cause() {
    let bytes = row("failed_entry", "with_failure");
    let entry = FailedShardEntry::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(entry.parent, manager_task());
    assert_eq!(entry.primary_term, 4);
    assert!(!entry.mark_as_stale);
    let failure = entry.failure.unwrap().exception;
    assert_eq!(failure.message.as_deref(), Some("bucket unreachable"));
    let cause = failure.cause.unwrap();
    assert_eq!(cause.message.as_deref(), Some("head read failed"));
}

#[test]
fn gateway_requests_read_their_shards() {
    let one =
        ShardRequest::read(&mut Input::new(&row("store_request", "parent_and_path"))).unwrap();
    assert_eq!(one.parent, manager_task());
    assert_eq!(one.shard, shard(2));
    assert_eq!(one.custom_data_path, "/data/custom");
    for kind in ["started_batch_request", "store_batch_request"] {
        let batch = BatchRequest::read(&mut Input::new(&row(kind, "two_shards"))).unwrap();
        let mut shards = batch.shards;
        shards.sort_by_key(|(s, _)| s.id);
        assert_eq!(
            shards,
            [(shard(0), String::new()), (shard(1), "/data/custom".into())],
            "{kind}"
        );
    }
}

#[test]
fn started_shard_answers_a_rust_node_writes_are_what_java_writes() {
    let node = node();
    let answer = |desc: &str, shard_answer: GatewayStartedShard| {
        let response = NodeGatewayStartedShards {
            node: node.clone(),
            shard: shard_answer,
        };
        assert_eq!(
            written(|out| response.write(out)),
            row("started_response", desc),
            "{desc}"
        );
    };
    answer("none", GatewayStartedShard::default());
    answer(
        "primary",
        GatewayStartedShard {
            allocation_id: Some("YWxsb2MtMDAwMQ".into()),
            primary: true,
            ..GatewayStartedShard::default()
        },
    );
    // The checkpoint's files are a Java hash map, built here in the order
    // it iterated them.
    let expected = ReplicationCheckpoint {
        shard: shard(0),
        primary_term: 2,
        segments_gen: 3,
        segment_infos_version: 17,
        length: 4408,
        codec: "Lucene101".into(),
        metadata: vec![
            (
                "_0.cfs".into(),
                StoreFileMetadata {
                    name: "_0.cfs".into(),
                    length: 4096,
                    checksum: "1x2y3z".into(),
                    written_by: "10.0.0".into(),
                    hash: Vec::new(),
                },
            ),
            ("segments_3".into(), segments_file()),
        ],
        created_timestamp: 1_766_620_800_000,
    };
    let recorded =
        NodeGatewayStartedShards::read(&mut Input::new(&row("started_response", "checkpoint")))
            .unwrap();
    assert_eq!(recorded.shard.checkpoint.as_ref(), Some(&expected));
    answer(
        "checkpoint",
        GatewayStartedShard {
            allocation_id: Some("YWxsb2MtMDAwMQ".into()),
            primary: false,
            store_exception: None,
            checkpoint: Some(expected),
        },
    );
}

#[test]
fn a_batch_answer_carries_a_null_per_shard() {
    let bytes = row("started_batch_response", "two_shards");
    let batch = NodeGatewayStartedShardsBatch::read(&mut Input::new(&bytes)).unwrap();
    let mut shards = batch.shards.clone();
    shards.sort_by_key(|(s, _)| s.id);
    assert_eq!(
        shards,
        [
            (
                shard(0),
                Some(GatewayStartedShard {
                    allocation_id: Some("YWxsb2MtMDAwMQ".into()),
                    primary: true,
                    ..GatewayStartedShard::default()
                })
            ),
            (shard(1), None),
        ]
    );
    // Built here in the recorded order, it writes the same bytes.
    let rebuilt = NodeGatewayStartedShardsBatch {
        node: node(),
        shards: shards.clone(),
    };
    assert_eq!(batch.shards, shards, "recorded in shard order");
    assert_eq!(written(|out| rebuilt.write(out)), bytes);
}

#[test]
fn store_answers_a_rust_node_writes_are_what_java_writes() {
    let empty = StoreFilesMetadata {
        shard: shard(0),
        snapshot: MetadataSnapshot::default(),
        leases: Vec::new(),
    };
    let response = NodeStoreFilesMetadata {
        node: node(),
        store: empty.clone(),
    };
    assert_eq!(
        written(|out| response.write(out)),
        row("store_response", "empty")
    );

    let full = NodeStoreFilesMetadata::read(&mut Input::new(&row("store_response", "full")))
        .unwrap()
        .store;
    let large = StoreFileMetadata {
        name: "_1.cfs".into(),
        length: 3_000_000_000,
        checksum: "4d5e".into(),
        written_by: "10.0.0".into(),
        hash: Vec::new(),
    };
    assert_eq!(full.snapshot.files, [large, segments_file()]);
    assert_eq!(full.snapshot.num_docs, 42);
    let mut user = full.snapshot.commit_user_data.clone();
    user.sort();
    assert_eq!(
        user,
        [
            ("history_uuid".into(), "aGlzdG9yeQ".into()),
            ("max_seq_no".into(), "41".into())
        ]
    );
    assert_eq!(
        full.leases,
        [RetentionLease {
            id: "peer_recovery/cnVzdC1tZW1iZXItMDAwMQ".into(),
            retaining_sequence_number: 42,
            timestamp: 1_766_620_800_000,
            source: "peer recovery".into(),
        }]
    );

    let batch = NodeStoreFilesMetadataBatch::read(&mut Input::new(&row(
        "store_batch_response",
        "empty_and_null",
    )))
    .unwrap();
    let mut shards = batch.shards;
    shards.sort_by_key(|(s, _)| s.id);
    assert_eq!(
        shards,
        [
            (
                shard(0),
                Some(StoreFilesEntry {
                    store: empty,
                    exception: None
                })
            ),
            (shard(1), None),
        ]
    );
    let failed = NodeStoreFilesMetadataBatch::read(&mut Input::new(&row(
        "store_batch_response",
        "exception",
    )))
    .unwrap();
    let entry = failed.shards[0].1.as_ref().unwrap();
    let exception = &entry.exception.as_ref().unwrap().exception;
    assert_eq!(exception.message.as_deref(), Some("bucket unreachable"));
}

/// Reads `bytes` as a message of `kind`, keeping only whether it read.
fn reads(kind: &str, bytes: &[u8]) -> Result<(), Error> {
    let mut input = Input::new(bytes);
    match kind {
        "started_entry" => StartedShardEntry::read(&mut input).map(drop),
        "failed_entry" => FailedShardEntry::read(&mut input).map(drop),
        "started_request" | "store_request" => ShardRequest::read(&mut input).map(drop),
        "started_batch_request" | "store_batch_request" => BatchRequest::read(&mut input).map(drop),
        "started_response" => NodeGatewayStartedShards::read(&mut input).map(drop),
        "started_batch_response" => NodeGatewayStartedShardsBatch::read(&mut input).map(drop),
        "store_response" => NodeStoreFilesMetadata::read(&mut input).map(drop),
        "store_batch_response" => NodeStoreFilesMetadataBatch::read(&mut input).map(drop),
        other => panic!("no codec for {other}"),
    }
}

#[test]
fn every_prefix_is_refused_and_no_byte_change_panics() {
    for (kind, desc, bytes) in rows() {
        for cut in 0..bytes.len() {
            assert!(
                reads(kind, &bytes[..cut]).is_err(),
                "{kind} {desc} cut at {cut} was read"
            );
        }
        let mut changed = bytes.clone();
        for at in 0..bytes.len().min(64) {
            for value in 0..=255u8 {
                changed[at] = value;
                // A value or an error; a panic fails the test.
                let _ = reads(kind, &changed);
            }
            changed[at] = bytes[at];
        }
    }
}

#[test]
fn shard_lifecycle_actions_are_named_as_stock_names_them() {
    assert_eq!(
        gateway_actions::STARTED_SHARDS,
        "internal:gateway/local/started_shards[n]"
    );
    assert_eq!(
        gateway_actions::STARTED_SHARDS_BATCH,
        "internal:gateway/local/started_shards_batch[n]"
    );
    assert_eq!(
        gateway_actions::SHARD_STORE,
        "internal:cluster/nodes/indices/shard/store[n]"
    );
    assert_eq!(
        gateway_actions::SHARD_STORE_BATCH,
        "internal:cluster/nodes/indices/shard/store/batch[n]"
    );
    assert_eq!(shard_actions::FAILURE, "internal:cluster/shard/failure");
}
