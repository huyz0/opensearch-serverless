//! What a shard's refresh leaves in the commit's user data: its own keys once,
//! other keys kept, and the ids a Java engine opens on.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn shard<'d>(dir: &'d ByteBuffersDirectory, clock: &Arc<AtomicU64>) -> Shard<'d> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    let clock = Arc::clone(clock);
    Shard::new(
        dir,
        w,
        mapping,
        3,
        Box::new(move || clock.load(Ordering::Relaxed)),
    )
    .expect("shard")
}

#[test]
fn a_refresh_keeps_other_commit_data_and_one_copy_of_its_own() {
    let dir = ByteBuffersDirectory::new();
    let clock = Arc::new(AtomicU64::new(0));
    {
        let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
        w.enable_explicit_documents().expect("explicit");
        w.set_live_commit_data(vec![("history_uuid".into(), "h".into())]);
        let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).unwrap();
        let tick = Arc::clone(&clock);
        let mut s = Shard::new(
            &dir,
            w,
            mapping,
            3,
            Box::new(move || tick.load(Ordering::Relaxed)),
        )
        .unwrap();
        for id in ["a", "b"] {
            s.index(id, br#"{"n":1}"#, false, &Expect::default())
                .unwrap();
            s.refresh().unwrap();
        }
    }
    let w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    let data = w.live_commit_data();
    let of = |key: &str| {
        data.iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(of("history_uuid"), ["h"]);
    assert_eq!(of("max_seq_no"), ["1"]);
    assert_eq!(of("local_checkpoint"), ["1"]);
}

#[test]
fn a_shard_made_from_nothing_commits_the_ids_a_java_engine_opens_on() {
    let dir = ByteBuffersDirectory::new();
    let clock = Arc::new(AtomicU64::new(0));
    let commit_data = |dir: &ByteBuffersDirectory| {
        let w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
        w.live_commit_data().to_vec()
    };
    let value = |data: &[(String, String)], key: &str| {
        let found: Vec<&str> = data
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(found.len(), 1, "{key} appears once in {data:?}");
        found[0].to_owned()
    };
    {
        let mut s = shard(&dir, &clock);
        s.index("a", br#"{"n":1}"#, false, &Expect::default())
            .unwrap();
        s.refresh().unwrap();
    }
    let data = commit_data(&dir);
    let (translog, history) = (value(&data, "translog_uuid"), value(&data, "history_uuid"));
    // InternalEngine's constructor refuses a commit with no translog_uuid.
    assert_eq!(translog.len(), 22, "a base64 UUID: {translog}");
    assert_eq!(history.len(), 22, "a base64 UUID: {history}");
    assert_ne!(translog, history);
    // `IndexShard` asserts the commit names the highest auto-generated id
    // timestamp; a shard that has taken none says so with -1.
    assert_eq!(value(&data, "max_unsafe_auto_id_timestamp"), "-1");
    // A later commit, by the same or a reopened shard, keeps them.
    {
        let mut s = shard(&dir, &clock);
        s.index("b", br#"{"n":2}"#, false, &Expect::default())
            .unwrap();
        s.refresh().unwrap();
    }
    let data = commit_data(&dir);
    assert_eq!(value(&data, "translog_uuid"), translog);
    assert_eq!(value(&data, "history_uuid"), history);
    assert_eq!(value(&data, "max_unsafe_auto_id_timestamp"), "-1");
}
