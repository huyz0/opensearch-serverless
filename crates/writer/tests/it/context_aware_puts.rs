//! docs/specs/context-aware-segments AC-8: the S3 requests a publish makes
//! with the setting on, against the setting off, for the same documents.

use std::sync::Arc;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::ShardRef;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;
use oss_writer::publish::ShardPublisher;
use oss_writer::takeover::{Engine, ShardEngine};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const SHARD: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};

const MAPPING: &[u8] = br#"{"properties":{"tenant":{"type":"keyword"},"n":{"type":"integer"}}}"#;

/// The request counts of publishing 999 interleaved documents of three
/// tenants: PUTs, GETs and LISTs.
fn publish_counts(context_aware: bool) -> (u64, u64, u64) {
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(MAPPING).expect("mapping");
    let mut s = Shard::new(&dir, w, mapping, 3, Box::new(|| 0)).expect("shard");
    if context_aware {
        s = s.with_context_aware(Some("tenant"), 128);
    }
    for i in 0..999 {
        let source = format!(r#"{{"tenant":"t{}","n":{i}}}"#, i % 3);
        s.index(
            &format!("d{i}"),
            source.as_bytes(),
            false,
            &Expect::default(),
        )
        .expect("indexed");
    }
    s.refresh().expect("refresh");
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut p = ShardPublisher::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    let before = |op| store.meter().count(op);
    let start = (before(S3Op::Put), before(S3Op::Get), before(S3Op::List));
    let mut engine = ShardEngine::new(&mut s, &dir, &mut p, "node-1", 3);
    engine.publish(3).expect("publishes");
    let m = store.meter();
    (
        m.count(S3Op::Put).saturating_sub(start.0),
        m.count(S3Op::Get).saturating_sub(start.1),
        m.count(S3Op::List).saturating_sub(start.2),
    )
}

#[test]
fn a_publish_puts_one_blob_a_partition_and_makes_no_extra_gets_or_lists() {
    let (off_put, off_get, off_list) = publish_counts(false);
    let (on_put, on_get, on_list) = publish_counts(true);
    eprintln!(
        "off: {off_put} PUT {off_get} GET {off_list} LIST; on: {on_put} PUT {on_get} GET {on_list} LIST"
    );
    // Three tenants make three segments: two more blobs than one segment.
    assert_eq!(on_put, off_put.saturating_add(2));
    assert_eq!(on_get, off_get);
    assert_eq!(on_list, 0);
    assert_eq!(off_list, 0);
}
