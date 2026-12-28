//! The peer recoveries and global checkpoint syncs a real stock 3.10.0
//! cluster ran between its nodes (`fixtures/stock-3.10.0/three-nodes`,
//! recorded by `scripts/stock-rig`): every message read through these
//! codecs and written back byte for byte, and each recovery's messages
//! checked against each other.

use std::collections::BTreeMap;

use oss_stock_wire::Error;
use oss_stock_wire::bulk::{Concrete, ReplicaResponse};
use oss_stock_wire::recovery::{
    self, CleanFilesRequest, FileChunkRequest, FilesInfoRequest, FinalizeRecoveryRequest,
    PrepareForTranslogRequest, RecoveryResponse, StartRecoveryRequest, TranslogOperationsRequest,
    TranslogOperationsResponse, actions as recovery_actions,
};
use oss_stock_wire::replication::{
    GlobalCheckpointSyncRequest, Operation, actions as replication_actions, read_concrete,
};
use oss_testkit::stock_fixtures::{Entry, FixtureSet, Kind};
use oss_transport::frame;
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

const MAX: usize = 64 << 20;

/// A recorded message, read.
#[derive(Debug)]
enum Decoded {
    Start(Box<StartRecoveryRequest>),
    Recovered(RecoveryResponse),
    FilesInfo(FilesInfoRequest),
    Chunk(FileChunkRequest),
    Clean(CleanFilesRequest),
    Prepare(PrepareForTranslogRequest),
    Ops(TranslogOperationsRequest),
    OpsDone(TranslogOperationsResponse),
    Finalize(FinalizeRecoveryRequest),
    Empty,
    CheckpointSync(Concrete<GlobalCheckpointSyncRequest>),
    Replica(ReplicaResponse),
}

fn decode(action: &str, kind: Kind, message: &[u8]) -> Result<Decoded, Error> {
    let mut input = Input::new(message);
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, MAX);
    let decoded = match (recovery::action(action), kind) {
        (Ok(recovery_actions::START_RECOVERY), Kind::Request) => {
            let r = StartRecoveryRequest::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Start(Box::new(r))
        }
        (Ok(recovery_actions::START_RECOVERY), Kind::Response) => {
            let r = RecoveryResponse::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Recovered(r)
        }
        (Ok(recovery_actions::FILES_INFO), Kind::Request) => {
            let r = FilesInfoRequest::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::FilesInfo(r)
        }
        (Ok(recovery_actions::FILE_CHUNK), Kind::Request) => {
            let r = FileChunkRequest::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Chunk(r)
        }
        (Ok(recovery_actions::CLEAN_FILES), Kind::Request) => {
            let r = CleanFilesRequest::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Clean(r)
        }
        (Ok(recovery_actions::PREPARE_TRANSLOG), Kind::Request) => {
            let r = PrepareForTranslogRequest::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Prepare(r)
        }
        (Ok(recovery_actions::TRANSLOG_OPS), Kind::Request) => {
            let r = TranslogOperationsRequest::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Ops(r)
        }
        (Ok(recovery_actions::TRANSLOG_OPS), Kind::Response) => {
            let r = TranslogOperationsResponse::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::OpsDone(r)
        }
        (Ok(recovery_actions::FINALIZE), Kind::Request) => {
            let r = FinalizeRecoveryRequest::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Finalize(r)
        }
        // `TransportResponse.Empty`.
        (Ok(_), Kind::Response) => Decoded::Empty,
        (Err(_), Kind::Request)
            if action == replication_actions::GLOBAL_CHECKPOINT_SYNC_REPLICA =>
        {
            let r = read_concrete(&mut input, true, GlobalCheckpointSyncRequest::read)?;
            r.write(&mut out, GlobalCheckpointSyncRequest::write)?;
            Decoded::CheckpointSync(r)
        }
        (Err(_), Kind::Response)
            if action == replication_actions::GLOBAL_CHECKPOINT_SYNC_REPLICA =>
        {
            let r = ReplicaResponse::read(&mut input)?;
            r.write(&mut out)?;
            Decoded::Replica(r)
        }
        other => panic!("no codec for {action} {other:?}"),
    };
    if input.remaining() != 0 {
        return Err(Error::malformed("a recorded message", "bytes left over"));
    }
    assert_eq!(buf, message, "{action}: re-encodes byte for byte");
    Ok(decoded)
}

fn read(set: &FixtureSet, entry: &Entry) -> Decoded {
    let bytes = set.bytes(entry).unwrap();
    let frame = frame::decode(&bytes, MAX).unwrap_or_else(|e| panic!("{}: {e}", entry.file));
    assert_eq!(frame.header.version, WireVersion::SHELL, "{}", entry.file);
    decode(&entry.action, entry.kind, &frame.message)
        .unwrap_or_else(|e| panic!("{}: {e}", entry.file))
}

fn is_ours(action: &str) -> bool {
    action.starts_with("internal:index/shard/recovery/")
        || action.starts_with("indices:admin/seq_no/")
        || action.starts_with("internal:index/seq_no/")
}

#[test]
fn every_recorded_recovery_and_sync_message_decodes_and_re_encodes() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let mut read_count = 0;
    for entry in set.entries().iter().filter(|e| is_ours(&e.action)) {
        assert_ne!(entry.kind, Kind::Error, "{} was refused", entry.file);
        if let Decoded::Empty = read(&set, entry) {
            assert_eq!(set.bytes(entry).unwrap().len(), 25, "{}", entry.file);
        }
        read_count += 1;
    }
    // 4 recoveries of 7 exchanges each, and 5 global checkpoint syncs.
    assert_eq!(read_count, 2 * (4 * 7 + 5));
}

/// Each recovery's messages from its source, by target node and its id
/// there (each node numbers its recoveries from 1).
#[derive(Default, Debug)]
struct Recovery {
    files: Option<FilesInfoRequest>,
    chunks: Vec<FileChunkRequest>,
    clean: Option<CleanFilesRequest>,
    ops: Vec<(TranslogOperationsRequest, TranslogOperationsResponse)>,
    finalize: Option<FinalizeRecoveryRequest>,
}

#[test]
fn each_recorded_recovery_agrees_with_itself() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let mut recoveries: BTreeMap<(u32, i64), Recovery> = BTreeMap::new();
    let mut starts = Vec::new();
    for action in recovery_actions::ALL {
        for request in set.frames(action, Kind::Request) {
            let answer = read(&set, set.response_to(request).unwrap());
            let node = request.to_node;
            match (read(&set, request), answer) {
                (Decoded::Start(r), Decoded::Recovered(a)) => starts.push((*r, a)),
                (Decoded::FilesInfo(r), Decoded::Empty) => {
                    let id = r.recovery_id;
                    recoveries.entry((node, id)).or_default().files = Some(r);
                }
                (Decoded::Chunk(r), Decoded::Empty) => {
                    recoveries
                        .entry((node, r.recovery_id))
                        .or_default()
                        .chunks
                        .push(r);
                }
                (Decoded::Clean(r), Decoded::Empty) => {
                    let id = r.recovery_id;
                    recoveries.entry((node, id)).or_default().clean = Some(r);
                }
                (Decoded::Prepare(r), Decoded::Empty) => {
                    recoveries.entry((node, r.recovery_id)).or_default();
                }
                (Decoded::Ops(r), Decoded::OpsDone(a)) => {
                    recoveries
                        .entry((node, r.recovery_id))
                        .or_default()
                        .ops
                        .push((r, a));
                }
                (Decoded::Finalize(r), Decoded::Empty) => {
                    let id = r.recovery_id;
                    recoveries.entry((node, id)).or_default().finalize = Some(r);
                }
                (r, a) => panic!("{action}: request {r:?} answered by {a:?}"),
            }
        }
    }
    assert_eq!(recoveries.len(), 4);
    assert_eq!(starts.len(), 4);
    let mut operations = 0;
    for (id, recovery) in &recoveries {
        let clean = recovery.clean.as_ref().unwrap();
        // The start this source answered: same recovery id and shard, and
        // an answer naming the files sent.
        let (start, response) = starts
            .iter()
            .find(|(s, a)| {
                s.recovery_id == id.1
                    && s.shard == clean.shard
                    && Some(&a.phase1_file_names) == recovery.files.as_ref().map(|f| &f.file_names)
            })
            .unwrap_or_else(|| panic!("{id:?}: no start"));
        assert!(!start.primary_relocation, "{id:?}");
        let files = recovery.files.as_ref().unwrap();
        let finalize = recovery.finalize.as_ref().unwrap();
        // The answer reports the files the files info named.
        assert_eq!(response.phase1_file_names, files.file_names, "{id:?}");
        assert_eq!(response.phase1_file_sizes, files.file_sizes, "{id:?}");
        // Every file sent arrives in chunks that end with a last chunk of
        // the file's length, each chunk naming the commit's checksum.
        for (name, size) in files.file_names.iter().zip(&files.file_sizes) {
            let chunks: Vec<_> = recovery.chunks.iter().filter(|c| &c.name == name).collect();
            let last = chunks.last().unwrap();
            assert!(last.last_chunk, "{id:?} {name}");
            let end = last.position + i64::try_from(last.content.len()).unwrap();
            assert_eq!(end, *size, "{id:?} {name}");
            let meta = clean
                .snapshot
                .files
                .iter()
                .find(|f| &f.name == name)
                .unwrap();
            assert_eq!(meta.checksum, last.checksum, "{id:?} {name}");
            assert_eq!(meta.length, *size, "{id:?} {name}");
        }
        assert_eq!(clean.shard, start.shard, "{id:?}");
        assert_eq!(finalize.shard, start.shard, "{id:?}");
        // The target's checkpoint after the operations covers every one sent.
        for (ops, done) in &recovery.ops {
            let top = ops.operations.iter().map(Operation::seq_no).max();
            assert!(top.unwrap_or(-1) <= done.local_checkpoint, "{id:?}");
            operations += ops.operations.len();
        }
        let sent: usize = recovery.ops.iter().map(|(o, _)| o.operations.len()).sum();
        assert_eq!(
            sent,
            usize::try_from(response.phase2_operations).unwrap(),
            "{id:?}"
        );
    }
    // The rig recovered its replicas before indexing, so the source replayed no
    // operations; framed operations are checked on Java's own recordings
    // (`tests/recovery.rs`).
    assert_eq!(operations, 0);
}

#[test]
fn recorded_checkpoint_syncs_answer_with_the_sent_checkpoint() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let action = replication_actions::GLOBAL_CHECKPOINT_SYNC_REPLICA;
    let mut pinned = 0;
    for request in set.frames(action, Kind::Request) {
        let answer = set.response_to(request).unwrap();
        match (read(&set, request), read(&set, answer)) {
            (Decoded::CheckpointSync(r), Decoded::Replica(a)) => {
                let sent = r.replica.unwrap().global_checkpoint;
                assert_eq!(a.global_checkpoint, sent, "{}", answer.file);
                assert!(a.local_checkpoint >= sent, "{}", answer.file);
                pinned += 1;
            }
            (r, a) => panic!("{action}: request {r:?} answered by {a:?}"),
        }
    }
    assert_eq!(pinned, 5);
}
