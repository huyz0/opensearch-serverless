//! docs/specs/manifest-docs AC-2: the live document count of a shard's commit.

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

const MAPPING: &[u8] = br#"{"properties":{"n":{"type":"long"}}}"#;

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(MAPPING).expect("mapping");
    Shard::new(dir, w, mapping, 3, Box::new(|| 0)).expect("shard")
}

fn index(s: &mut Shard<'_>, id: &str, body: &str) {
    s.index(id, body.as_bytes(), false, &Expect::default())
        .unwrap();
}

#[test]
fn a_shard_with_no_commit_has_no_count() {
    let dir = ByteBuffersDirectory::new();
    let s = shard(&dir);
    assert_eq!(s.live_docs(), None);
}

#[test]
fn the_count_is_the_live_documents_of_every_segment_of_the_commit() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    for id in ["1", "2", "3"] {
        index(&mut s, id, r#"{"n":1}"#);
    }
    s.refresh().unwrap();
    assert_eq!(s.live_docs(), Some(3));
    index(&mut s, "4", r#"{"n":1}"#);
    index(&mut s, "2", r#"{"n":2}"#);
    s.delete("3", &Expect::default()).unwrap();
    s.refresh().unwrap();
    assert_eq!(s.live_docs(), Some(3), "1, 2 (replaced) and 4 are live");
}

const NESTED: &str = r#"{"properties":{"title":{"type":"keyword"},"c":{"type":"nested","properties":{"w":{"type":"keyword"}}}}}"#;

fn nested_shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let on = oss_writer::mapping::ParseOptions {
        nested: true,
        ..Default::default()
    };
    let mapping = Mapping::parse_with(NESTED.as_bytes(), on).expect("mapping");
    Shard::new(dir, w, mapping, 3, Box::new(|| 0)).expect("shard")
}

#[test]
fn the_count_leaves_out_nested_child_documents_as_the_plugins_docs_count_does() {
    let dir = ByteBuffersDirectory::new();
    let mut s = nested_shard(&dir);
    index(
        &mut s,
        "1",
        r#"{"title":"a","c":[{"w":"x"},{"w":"y"},{"w":"z"}]}"#,
    );
    index(&mut s, "2", r#"{"title":"b","c":[{"w":"x"}]}"#);
    index(&mut s, "3", r#"{"title":"c"}"#);
    s.refresh().unwrap();
    assert_eq!(s.live_docs(), Some(3), "three documents, four children");
    // an update that leaves two children, and a delete of a block with one
    index(&mut s, "1", r#"{"title":"a2","c":[{"w":"q"},{"w":"r"}]}"#);
    s.delete("2", &Expect::default()).unwrap();
    s.refresh().unwrap();
    assert_eq!(s.live_docs(), Some(2), "1 (replaced) and 3 are live");
}
