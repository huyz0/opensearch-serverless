//! The stock shard against stock OpenSearch 3.10.0's own, recorded by
//! `tests/fixtures/engine/record.py` (recipe in its README): the same
//! operations answer as Java's `InternalEngine` answered, and a shard
//! directory and translog Java wrote, cut by a kill after a flush, opens
//! and replays to the state Java acknowledged.

#[path = "engine_ops/mod.rs"]
mod engine_ops;

use oss_stock_engine::engine::Schema;
use std::path::Path;
use std::sync::Arc;

use lucene_store::{ByteBuffersDirectory, FsDirectory};
use oss_doc::mapping::Mapping;
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::translog::{FsDisk, MemDisk, TranslogDisk};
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

#[test]
fn every_operation_answers_as_java_answered() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let disk: Arc<dyn TranslogDisk> = disk;
    let mut shard =
        LocalShard::create(&dir, disk, Schema::new(mapping()), 1, Box::new(|| 0)).expect("creates");
    let ops = engine_ops::read_json("ops.json");
    let answers = engine_ops::run(&mut shard, &ops);
    let java = engine_ops::read_json("java-results.json");
    let java = java.as_array().expect("a list");
    assert_eq!(answers.len(), java.len());
    for (i, (rust, java)) in answers.iter().zip(java).enumerate() {
        assert_eq!(rust, java, "operation {i}: {}", ops[i]);
    }
    // Java's live documents after the same operations: what its shard
    // holds once the translog replays (the next test).
    assert_eq!(get(&mut shard, "a"), None);
    assert_eq!(get(&mut shard, "b"), None);
    assert_eq!(get(&mut shard, "c"), None);
    assert_eq!(
        get(&mut shard, "d"),
        Some((8, 12, 1, r#"{"n":10}"#.to_owned()))
    );
    assert_eq!(
        get(&mut shard, "e"),
        Some((7, 1, 1, r#"{"n":8}"#.to_owned()))
    );
}

fn get(shard: &mut LocalShard<'_>, id: &str) -> Option<(i64, i64, i64, String)> {
    shard.get(id, true).expect("reads").map(|f| {
        (
            f.seq_no,
            f.version,
            f.primary_term,
            String::from_utf8(f.source).expect("utf-8"),
        )
    })
}

#[test]
fn a_shard_java_wrote_opens_and_replays_what_its_commit_missed() {
    let tmp = TempDir::new("engine-java-written");
    let written = engine_ops::fixtures().join("java-written");
    copy_dir(&written.join("index"), &tmp.path().join("index"));
    copy_dir(&written.join("translog"), &tmp.path().join("translog"));
    let dir = FsDirectory::open(tmp.path().join("index"));
    let disk: Arc<dyn TranslogDisk> =
        Arc::new(FsDisk::new(tmp.path().join("translog")).expect("translog disk"));
    let (mut shard, replayed) =
        LocalShard::open(&dir, disk, Schema::new(mapping()), 1, Box::new(|| 0))
            .expect("opens Java's shard");
    // The commit holds 0..=6 (java-written.java.txt); 7, 8 and 9 were
    // acknowledged after it and live in the translog only.
    assert_eq!(replayed, 3);
    let stats = shard.seq_no_stats();
    assert_eq!((stats.max_seq_no, stats.local_checkpoint), (9, 9));
    let get = |shard: &mut LocalShard<'_>, id: &str| {
        shard.get(id, false).expect("reads").map(|f| {
            (
                f.seq_no,
                f.version,
                f.primary_term,
                String::from_utf8(f.source).expect("utf-8"),
            )
        })
    };
    assert_eq!(get(&mut shard, "a"), None, "deleted at 9");
    assert_eq!(get(&mut shard, "b"), None, "deleted at 4");
    assert_eq!(
        get(&mut shard, "d"),
        Some((8, 12, 1, r#"{"n":10}"#.to_owned()))
    );
    assert_eq!(
        get(&mut shard, "e"),
        Some((7, 1, 1, r#"{"n":8}"#.to_owned()))
    );
    let next = shard
        .index("f", br#"{"n":11}"#, None, false, &Default::default())
        .expect("writes on");
    assert_eq!(next.seq_no, 10);
}

/// The lines `ShardDump.java` prints after `CheckIndex`'s, read in Rust:
/// the newest commit's user data (UUIDs masked) and the live documents.
fn rust_dump(dir: &FsDirectory, shard: &mut LocalShard<'_>) -> Vec<String> {
    let commits = lucene_index::index_file_deleter::list_commits(dir).expect("lists commits");
    let newest = commits.last().expect("a commit");
    let mut data: Vec<(String, String)> = newest.user_data().to_vec();
    data.sort();
    let mut lines: Vec<String> = data
        .into_iter()
        .map(|(k, v)| {
            let v = if k.ends_with("_uuid") {
                format!("<uuid {}>", v.len())
            } else {
                v
            };
            format!("commit {k}={v}")
        })
        .collect();
    let mut docs = Vec::new();
    oss_shard_engine::scan_live(dir, |d| {
        docs.push((
            d.id.to_owned(),
            d.routing.map(str::to_owned),
            d.source.to_vec(),
        ));
        Ok(())
    })
    .expect("scans");
    lines.push(format!("live_docs {}", docs.len()));
    let mut doc_lines = Vec::new();
    for (id, routing, source) in docs {
        // The reader of the newest commit: no refresh since the flush.
        let found = shard.get(&id, false).expect("reads").expect("found");
        doc_lines.push(format!(
            "doc {id} seq_no={} term={} version={} routing={} source={}",
            found.seq_no,
            found.primary_term,
            found.version,
            routing.as_deref().unwrap_or("null"),
            String::from_utf8(source).expect("utf-8"),
        ));
    }
    doc_lines.sort();
    lines.extend(doc_lines);
    lines
}

/// AC-4 between recordings: the shard `examples/write_shard.rs` writes
/// still reads, in Rust, as the dump Java made of it.
#[test]
fn a_shard_rust_writes_still_dumps_as_java_read_it() {
    let tmp = TempDir::new("engine-rust-written");
    let dir = FsDirectory::open(tmp.path().join("index"));
    std::fs::create_dir_all(tmp.path().join("index")).expect("makes the index directory");
    std::fs::create_dir_all(tmp.path().join("translog")).expect("makes the translog directory");
    let disk: Arc<dyn TranslogDisk> =
        Arc::new(FsDisk::new(tmp.path().join("translog")).expect("translog disk"));
    let mut shard =
        LocalShard::create(&dir, disk, Schema::new(mapping()), 1, Box::new(|| 0)).expect("creates");
    engine_ops::run(&mut shard, &engine_ops::read_json("ops.json"));
    let dumped = rust_dump(&dir, &mut shard);
    #[allow(clippy::disallowed_methods)] // A small fixture, read whole.
    let recorded = std::fs::read_to_string(engine_ops::fixtures().join("rust-written.java.txt"))
        .expect("reads the dump");
    let mut java: Vec<String> = recorded.lines().skip(1).map(str::to_owned).collect();
    let docs = java.split_off(
        java.iter()
            .position(|l| l.starts_with("live_docs"))
            .expect("docs")
            + 1,
    );
    let mut docs = docs;
    docs.sort();
    java.extend(docs);
    assert_eq!(dumped, java);
}
