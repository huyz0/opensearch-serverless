//! The recovering copy's half of a peer recovery against stock OpenSearch
//! 3.10.0: what peer recovery says of a shard Java wrote, a file-based
//! recovery of that shard into an empty directory, refused and cancelled
//! recoveries, and the starting sequence number
//! ([spec](../../../docs/specs/stock-peer-recovery/SPEC.md), AC-1, AC-3 to
//! AC-5).

// ARITH: test sizes, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

// Only the fixtures' directory is used here.
#[allow(dead_code)]
mod engine_ops;

use std::path::Path;
use std::sync::Arc;

use lucene_store::{ByteBuffersDirectory, Directory, FsDirectory};
use oss_doc::mapping::Mapping;
use oss_shard_engine::TRANSLOG_UUID_KEY;
use oss_stock_engine::engine::{EngineError, LocalShard, Replicated};
use oss_stock_engine::recovery::{
    RecoveryTarget, last_commit_metadata, recovery_diff, start_metadata, starting_seq_no,
};
use oss_stock_engine::seqno::UNASSIGNED_SEQ_NO;
use oss_stock_engine::translog::{
    FsDisk, MemDisk, Operation, TranslogDisk, read_global_checkpoint,
};
use oss_stock_wire::gateway::store::MetadataSnapshot;
use oss_testkit::TempDir;

fn mapping() -> Arc<Mapping> {
    Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"))
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("makes the copy");
    for entry in std::fs::read_dir(from).expect("lists the fixture") {
        let entry = entry.expect("an entry");
        std::fs::copy(entry.path(), to.join(entry.file_name())).expect("copies a file");
    }
}

/// A copy of the shard stock 3.10.0 wrote: commit 0..=6, translog to 9.
fn java_written(tmp: &TempDir) -> (FsDirectory, Arc<dyn TranslogDisk>) {
    let written = engine_ops::fixtures().join("java-written");
    copy_dir(&written.join("index"), &tmp.path().join("index"));
    copy_dir(&written.join("translog"), &tmp.path().join("translog"));
    let dir = FsDirectory::open(tmp.path().join("index"));
    let disk: Arc<dyn TranslogDisk> =
        Arc::new(FsDisk::new(tmp.path().join("translog")).expect("translog disk"));
    (dir, disk)
}

/// The lines `StoreMetadata.java` prints, from a Rust snapshot.
fn lines(md: &MetadataSnapshot) -> Vec<String> {
    let mut out: Vec<String> = md
        .files
        .iter()
        .map(|f| {
            let hash: String = f.hash.iter().map(|b| format!("{b:02x}")).collect();
            format!(
                "file {} length={} checksum={} written_by={} hash={hash}",
                f.name, f.length, f.checksum, f.written_by
            )
        })
        .collect();
    out.sort();
    let mut data = md.commit_user_data.clone();
    data.sort();
    out.extend(data.iter().map(|(k, v)| format!("user_data {k}={v}")));
    out.push(format!("num_docs {}", md.num_docs));
    out
}

/// `store-metadata.txt`, a small fixture read whole.
fn java_metadata() -> String {
    #[allow(clippy::disallowed_methods)]
    let text = std::fs::read_to_string(engine_ops::fixtures().join("store-metadata.txt"));
    text.expect("reads the fixture")
}

#[test]
fn a_java_commit_reads_as_javas_store_metadata() {
    let tmp = TempDir::new("recovery-metadata");
    let (dir, _) = java_written(&tmp);
    let md = last_commit_metadata(&dir)
        .expect("reads")
        .expect("a commit");
    let java = java_metadata();
    let java: Vec<&str> = java
        .lines()
        .filter(|l| !l.starts_with("empty_commit_version"))
        .collect();
    assert_eq!(lines(&md), java);
}

#[test]
fn an_empty_commit_is_named_by_javas_oldest_readable_version() {
    let dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    drop(LocalShard::create(&dir, disk, mapping(), 1, Box::new(|| 0)).expect("creates"));
    let md = last_commit_metadata(&dir)
        .expect("reads")
        .expect("a commit");
    let java = java_metadata();
    let version = java
        .lines()
        .find_map(|l| l.strip_prefix("empty_commit_version "))
        .expect("recorded");
    assert_eq!(md.files.len(), 1);
    assert_eq!(md.files[0].written_by, version);
    assert_eq!(md.num_docs, 0);
    assert_eq!(
        last_commit_metadata(&ByteBuffersDirectory::new()).expect("reads"),
        None
    );
}

/// What a source sends for its commit `md` from `from`: each file of the
/// diff in chunks of `chunk`, the second chunk of each file before the
/// first, as two chunks in flight may arrive.
fn send_files(
    target: &mut RecoveryTarget<'_>,
    from: &dyn Directory,
    md: &MetadataSnapshot,
    chunk: usize,
) -> Result<(), EngineError> {
    target.files_info()?;
    let diff = recovery_diff(md, &MetadataSnapshot::default());
    for file in diff.missing.iter().chain(&diff.different) {
        let bytes = from.open(&file.name).expect("opens").to_vec();
        let mut parts: Vec<(u64, Vec<u8>, bool)> = bytes
            .chunks(chunk)
            .enumerate()
            .map(|(i, c)| {
                (
                    (i * chunk) as u64,
                    c.to_vec(),
                    (i + 1) * chunk >= bytes.len(),
                )
            })
            .collect();
        if parts.len() > 1 {
            parts.swap(0, 1);
        }
        for (pos, content, last) in parts {
            target.file_chunk(file, pos, content, last)?;
        }
    }
    Ok(())
}

/// The operations Java's translog holds from `from` on, read without
/// replaying them (a replay's flush would trim them away).
fn source_ops(dir: &FsDirectory, disk: Arc<dyn TranslogDisk>, from: i64) -> (Vec<Operation>, i64) {
    let mut source =
        LocalShard::open_skipping_translog(dir, disk, mapping(), 1, Box::new(|| 0)).expect("opens");
    let mut snapshot = source.translog_snapshot(from, i64::MAX).expect("snapshot");
    let mut ops = Vec::new();
    while let Some(op) = snapshot.next().expect("reads") {
        ops.push(op);
    }
    let max = ops.iter().map(Operation::seq_no).max().unwrap_or(-1);
    (ops, max)
}

#[test]
fn a_shard_java_wrote_recovers_file_based_into_an_empty_copy() {
    let tmp = TempDir::new("recovery-java-source");
    let (source_dir, source_disk) = java_written(&tmp);
    let md = last_commit_metadata(&source_dir)
        .expect("reads")
        .expect("a commit");
    let java_translog = md
        .commit_user_data
        .iter()
        .find(|(k, _)| k == TRANSLOG_UUID_KEY)
        .map(|(_, v)| v.clone())
        .expect("named");
    let global_checkpoint =
        read_global_checkpoint(source_disk.as_ref(), &java_translog).expect("reads");

    let target_tmp = TempDir::new("recovery-java-target");
    let target_dir = FsDirectory::open(target_tmp.path().join("index"));
    let target_disk: Arc<dyn TranslogDisk> =
        Arc::new(FsDisk::new(target_tmp.path().join("translog")).expect("disk"));
    let mut target = RecoveryTarget::new(
        &target_dir,
        Arc::clone(&target_disk),
        mapping(),
        1,
        Box::new(|| 0),
        "r1",
        1 << 20,
    );
    send_files(&mut target, &source_dir, &md, 128).expect("files land");
    target.clean_files(&md, global_checkpoint).expect("cleans");
    assert!(target.engine().is_none(), "no engine before it opens");
    target.prepare_for_translog().expect("opens");
    // The opened engine answers for the copy while it recovers: its
    // checkpoint is the commit's.
    let opened = target.engine().expect("opened");
    assert_eq!(opened.seq_no_stats().local_checkpoint, 6);
    // Above the commit's local checkpoint (6): 7, 8 and 9.
    let (ops, max_seq_no) = source_ops(&source_dir, source_disk, 7);
    assert_eq!(ops.len(), 3);
    let checkpoint = target.index_translog_ops(&ops, -1).expect("applies");
    assert_eq!(checkpoint, max_seq_no);
    target.finalize(max_seq_no, 6).expect("finalizes");
    let mut shard = target.into_shard().expect("hands over");

    let stats = shard.seq_no_stats();
    assert_eq!(
        (
            stats.max_seq_no,
            stats.local_checkpoint,
            stats.global_checkpoint
        ),
        (9, 9, 9)
    );
    assert_ne!(shard.translog_uuid(), java_translog, "a new translog");
    let got = |shard: &mut LocalShard<'_>, id: &str| {
        shard.get(id, false).expect("reads").map(|f| {
            (
                f.seq_no,
                f.version,
                String::from_utf8(f.source).expect("utf-8"),
            )
        })
    };
    assert_eq!(got(&mut shard, "a"), None, "deleted at 9");
    assert_eq!(
        got(&mut shard, "d"),
        Some((8, 12, r#"{"n":10}"#.to_owned()))
    );
    assert_eq!(got(&mut shard, "e"), Some((7, 1, r#"{"n":8}"#.to_owned())));
    drop(shard);

    // The commit names the new translog and holds every operation; no
    // temporary file is left.
    let after = last_commit_metadata(&target_dir)
        .expect("reads")
        .expect("a commit");
    let data = |k: &str| {
        after
            .commit_user_data
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
    };
    assert_ne!(data(TRANSLOG_UUID_KEY), Some(java_translog));
    assert_eq!(data("local_checkpoint").as_deref(), Some("9"));
    assert!(
        target_dir
            .list_all()
            .expect("lists")
            .iter()
            .all(|n| !n.starts_with("recovery."))
    );
    let (reopened, replayed) =
        LocalShard::open(&target_dir, target_disk, mapping(), 1, Box::new(|| 0)).expect("reopens");
    assert_eq!((replayed, reopened.seq_no_stats().local_checkpoint), (0, 9));
}

#[test]
fn a_corrupt_file_or_a_cancel_leaves_no_temporary_file() {
    let tmp = TempDir::new("recovery-corrupt-source");
    let (source_dir, _) = java_written(&tmp);
    let md = last_commit_metadata(&source_dir)
        .expect("reads")
        .expect("a commit");
    let target_dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    {
        let mut target = RecoveryTarget::new(
            &target_dir,
            Arc::clone(&disk),
            mapping(),
            1,
            Box::new(|| 0),
            "bad",
            1 << 20,
        );
        target.files_info().expect("info");
        let file = md
            .files
            .iter()
            .find(|f| f.name == "_0.cfs")
            .expect("a file");
        let mut bytes = source_dir.open(&file.name).expect("opens").to_vec();
        bytes[100] ^= 0x20;
        let refused = target.file_chunk(file, 0, bytes, true);
        assert!(
            matches!(&refused, Err(EngineError::Corrupted(m)) if m.contains("_0.cfs")),
            "{refused:?}"
        );
    }
    assert!(target_dir.list_all().expect("lists").is_empty());
    {
        let mut target = RecoveryTarget::new(
            &target_dir,
            Arc::clone(&disk),
            mapping(),
            1,
            Box::new(|| 0),
            "cancel",
            1 << 20,
        );
        let file = md
            .files
            .iter()
            .find(|f| f.name == "_0.cfs")
            .expect("a file");
        let bytes = source_dir.open(&file.name).expect("opens").to_vec();
        target
            .file_chunk(file, 0, bytes[..1000].to_vec(), false)
            .expect("takes");
        assert!(target.prepare_for_translog().is_err(), "a file is part way");
    }
    assert!(target_dir.list_all().expect("lists").is_empty());
}

#[test]
fn steps_out_of_order_are_refused() {
    let dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    let mut target = RecoveryTarget::new(&dir, disk, mapping(), 1, Box::new(|| 0), "o", 0);
    assert!(matches!(
        target.index_translog_ops(&[], -1),
        Err(EngineError::Recovery(_))
    ));
    assert!(matches!(
        target.finalize(0, -2),
        Err(EngineError::Recovery(_))
    ));
    assert!(target.into_shard().is_err());
}

#[test]
fn the_kept_files_must_be_the_sources() {
    let tmp = TempDir::new("recovery-verify-source");
    let (source_dir, _) = java_written(&tmp);
    let md = last_commit_metadata(&source_dir)
        .expect("reads")
        .expect("a commit");
    let target_dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    let mut target = RecoveryTarget::new(
        &target_dir,
        disk,
        mapping(),
        1,
        Box::new(|| 0),
        "v",
        1 << 20,
    );
    send_files(&mut target, &source_dir, &md, 4096).expect("files land");
    let mut other = md.clone();
    if let Some(f) = other.files.iter_mut().find(|f| f.name == "_0.cfe") {
        f.checksum = "0".to_owned();
    }
    let refused = target.clean_files(&other, 9);
    assert!(
        matches!(&refused, Err(EngineError::Recovery(m)) if m.contains("_0.cfe")),
        "{refused:?}"
    );
    // Java's IllegalStateException: no file is corrupt, so the copy is not
    // wiped; the next recovery compares it again.
    assert!(
        !target_dir.list_all().expect("lists").is_empty(),
        "a mismatched copy is kept"
    );
}

#[test]
fn the_start_replays_only_up_to_the_global_checkpoint() {
    let dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    assert_eq!(
        starting_seq_no(&dir, Arc::clone(&disk), mapping(), 1, Box::new(|| 0), true),
        UNASSIGNED_SEQ_NO,
        "no commit"
    );
    assert_eq!(
        start_metadata(&dir, disk.as_ref(), 5),
        (MetadataSnapshot::default(), UNASSIGNED_SEQ_NO)
    );
    {
        let mut shard = LocalShard::create(&dir, Arc::clone(&disk), mapping(), 1, Box::new(|| 0))
            .expect("creates");
        for seq_no in 0..5 {
            index(&mut shard, seq_no);
        }
        shard.set_global_checkpoint(1);
        shard.flush(true).expect("flushes 0..=4, unsafe at 1");
        for seq_no in 5..7 {
            index(&mut shard, seq_no);
        }
        shard.sync().expect("syncs");
    }
    let start = starting_seq_no(&dir, Arc::clone(&disk), mapping(), 1, Box::new(|| 0), false);
    assert_eq!(start, 0, "without replay: the empty safe commit");
    let start = starting_seq_no(&dir, Arc::clone(&disk), mapping(), 1, Box::new(|| 0), true);
    assert_eq!(start, 2, "replayed 0 and 1, committed them");
    let (md, asked) = start_metadata(&dir, disk.as_ref(), start);
    assert_eq!(asked, 2);
    assert!(!md.files.is_empty());
    let mut shard =
        LocalShard::open_skipping_translog(&dir, Arc::clone(&disk), mapping(), 1, Box::new(|| 0))
            .expect("opens");
    assert!(shard.get("d1", false).expect("reads").is_some());
    assert!(
        shard.get("d2", false).expect("reads").is_none(),
        "above the global checkpoint"
    );
}

#[test]
fn the_start_is_unassigned_without_the_translog() {
    let dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    drop(LocalShard::create(&dir, disk, mapping(), 1, Box::new(|| 0)).expect("creates"));
    let other: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    assert_eq!(
        starting_seq_no(&dir, Arc::clone(&other), mapping(), 1, Box::new(|| 0), true),
        UNASSIGNED_SEQ_NO
    );
    assert_eq!(
        start_metadata(&dir, other.as_ref(), 0),
        (MetadataSnapshot::default(), UNASSIGNED_SEQ_NO)
    );
}

fn index(shard: &mut LocalShard<'_>, seq_no: i64) {
    let id = format!("d{seq_no}");
    shard
        .apply(&Replicated::Index {
            id: &id,
            source: br#"{"n":1}"#,
            routing: None,
            seq_no,
            primary_term: 1,
            version: 1,
            auto_generated_id_timestamp: -1,
        })
        .expect("applies");
}

#[test]
fn operations_wait_for_the_files_to_be_cleaned() {
    let tmp = TempDir::new("recovery-prepare-early");
    let (source_dir, _) = java_written(&tmp);
    let md = last_commit_metadata(&source_dir)
        .expect("reads")
        .expect("a commit");
    let target_dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    let mut target = RecoveryTarget::new(
        &target_dir,
        disk,
        mapping(),
        1,
        Box::new(|| 0),
        "p",
        1 << 20,
    );
    send_files(&mut target, &source_dir, &md, 4096).expect("files land");
    let early = target.prepare_for_translog();
    assert!(
        matches!(&early, Err(EngineError::Recovery(m)) if m.contains("not cleaned")),
        "{early:?}"
    );
}
