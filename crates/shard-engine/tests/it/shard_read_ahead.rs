//! docs/specs/stock-write-path AC-3: a source read ahead of the shard is
//! indexed as the shard would have read it, and one read against a plan the
//! shard no longer holds is read again.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::{Expect, Fetched, Shard};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(br#"{"properties":{}}"#).expect("mapping");
    Shard::new(dir, w, mapping, 1, Box::new(|| 0)).expect("shard")
}

fn source(i: usize) -> String {
    match i % 4 {
        0 => format!(r#"{{"a":"one {i}","n":{i}}}"#),
        1 => format!(r#"{{"n":{i},"a":"two"}}"#),
        // A field the first plans have not numbered: the mapping grows.
        2 => format!(r#"{{"a":"three","b{}":"new"}}"#, i % 3),
        _ => format!(r#"{{"a":"four","n":{i},"b0":"x"}}"#),
    }
}

fn gets(s: &mut Shard<'_>, n: usize) -> Vec<Option<Fetched>> {
    (0..n)
        .map(|i| s.get(&format!("id{i}"), true).expect("get"))
        .collect()
}

#[test]
fn sources_read_ahead_in_batches_index_as_sources_read_in_place() {
    let (d1, d2) = (ByteBuffersDirectory::new(), ByteBuffersDirectory::new());
    let (mut ahead, mut here) = (shard(&d1), shard(&d2));
    let n = 60;
    for batch in (0..n).collect::<Vec<_>>().chunks(10) {
        // Every source of a batch is read against the plan the batch began
        // with, as the node reads a bulk before it locks the copy.
        let plan = ahead.fast_plan();
        let read: Vec<_> = batch
            .iter()
            .map(|&i| {
                let src = source(i);
                plan.as_ref()
                    .and_then(|p| Shard::read_ahead(p, &format!("id{i}"), src.as_bytes(), None))
            })
            .collect();
        for (&i, r) in batch.iter().zip(read) {
            let (id, src) = (format!("id{i}"), source(i));
            let a = ahead
                .index_read(&id, src.as_bytes(), None, false, &Expect::default(), r)
                .expect("read ahead");
            let h = here
                .index(&id, src.as_bytes(), false, &Expect::default())
                .expect("read in place");
            assert_eq!(a, h, "document {i}");
        }
    }
    assert_eq!(gets(&mut ahead, n), gets(&mut here, n));
    assert_eq!(
        ahead.refreshed_live_docs().expect("count"),
        here.refreshed_live_docs().expect("count")
    );
}

#[test]
fn a_source_read_against_another_shards_plan_is_read_again() {
    let (d1, d2) = (ByteBuffersDirectory::new(), ByteBuffersDirectory::new());
    let (mut mine, mut other) = (shard(&d1), shard(&d2));
    // The two shards number the same fields in opposite orders.
    mine.index("m", br#"{"a":"x","n":1}"#, false, &Expect::default())
        .expect("index");
    other
        .index("o", br#"{"n":1,"a":"x"}"#, false, &Expect::default())
        .expect("index");
    let src = br#"{"a":"y","n":2}"#;
    // Both plans current, so only the plans' identity tells them apart.
    mine.fast_plan().expect("my plan");
    let foreign = other.fast_plan().expect("a plan");
    let read = Shard::read_ahead(&foreign, "d", src, None);
    assert!(read.is_some(), "the control: the other plan reads it");
    mine.index_read("d", src, None, false, &Expect::default(), read)
        .expect("read again");
    let want = mine.get("d", true).expect("get").expect("live");
    assert_eq!(want.source, src);
    assert_eq!(mine.refreshed_live_docs().expect("count"), 2);
}

#[test]
fn a_routed_source_is_not_read_ahead() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    s.index("x", br#"{"a":"x"}"#, false, &Expect::default())
        .expect("index");
    let plan = s.fast_plan().expect("a plan");
    assert!(Shard::read_ahead(&plan, "d", br#"{"a":"y"}"#, None).is_some());
    assert!(Shard::read_ahead(&plan, "d", br#"{"a":"y"}"#, Some("r")).is_none());
}
