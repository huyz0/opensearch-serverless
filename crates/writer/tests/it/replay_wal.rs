//! A write-log record replayed through `ReplayWal`: every field reaches the
//! shared engine's recovered operation, routing and a missing identity
//! included.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_format::WalRecord;
use oss_writer::index::{ReplayWal, Shard};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    Shard::new(dir, w, mapping, 5, Box::new(|| 0)).expect("shard")
}

#[test]
fn a_record_reaches_the_engine_with_every_field() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let routed = WalRecord::index("a".to_owned(), r#"{"n":1}"#.to_owned(), 7, 2, 4)
        .with_routing(Some("r1"))
        .expect("routing");
    assert!(s.replay(&routed).expect("replays"));
    let got = s.get("a", true).expect("reads").expect("found");
    assert_eq!((got.seq_no, got.primary_term, got.version), (7, 2, 4));
    assert_eq!(got.routing.as_deref(), Some("r1"));
    assert!(
        s.replay(&WalRecord::index_unsequenced(
            "b".to_owned(),
            r#"{"n":2}"#.to_owned()
        ))
        .expect("replays")
    );
    let fresh = s.get("b", true).expect("reads").expect("found");
    assert_eq!(
        (fresh.seq_no, fresh.primary_term, fresh.version),
        (8, 5, 1),
        "numbered after what is held, under this shard's term"
    );
    assert!(
        s.replay(&WalRecord::deletion("a".to_owned(), 9, 2, 5))
            .expect("deletes")
    );
    assert!(s.get("a", true).expect("reads").is_none());
}
