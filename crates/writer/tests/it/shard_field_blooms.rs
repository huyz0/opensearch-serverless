//! docs/specs/prune-term-bloom AC-2/AC-7: term filters of a shard's commit.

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

const MAPPING: &[u8] = br#"{"properties":{
    "region":{"type":"keyword","fields":{"raw":{"type":"keyword"}}},
    "title":{"type":"text"},"n":{"type":"long"},
    "wide":{"type":"keyword"}}}"#;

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
fn every_term_of_every_segment_is_in_the_filter_and_a_stranger_is_not() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    index(
        &mut s,
        "1",
        r#"{"region":"us","title":"Hello World","n":1}"#,
    );
    s.refresh().unwrap();
    index(
        &mut s,
        "2",
        r#"{"region":["eu","ap"],"title":"second doc"}"#,
    );
    s.refresh().unwrap();
    let digest = s.pruning_digest_with_blooms(256).expect("a digest");
    let blooms = digest.blooms();
    let region = blooms.field("region").expect("region filter");
    for t in ["us", "eu", "ap"] {
        assert!(region.bloom.may_contain(t.as_bytes()), "{t}");
    }
    assert!(!region.bloom.may_contain(b"zz"));
    assert_eq!(region.terms, 3);
    // Multi-field leaves have a filter of their own, text terms are analysed.
    assert!(blooms.field("region.raw").is_some());
    let title = blooms.field("title").expect("title filter");
    assert!(title.bloom.may_contain(b"hello") && title.bloom.may_contain(b"second"));
    assert!(
        !title.bloom.may_contain(b"Hello"),
        "the filter holds indexed terms"
    );
    assert!(blooms.field("n").is_none(), "numbers are not term-filtered");
    assert!(
        blooms.field("wide").is_none(),
        "an unheld field has no entry"
    );
}

#[test]
fn a_field_over_the_term_cap_has_no_filter_and_zero_writes_none() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    for i in 0..20 {
        index(
            &mut s,
            &i.to_string(),
            &format!(r#"{{"wide":"v{i}","region":"us"}}"#),
        );
    }
    s.refresh().unwrap();
    let digest = s.pruning_digest_with_blooms(8).expect("a digest");
    assert!(digest.blooms().field("wide").is_none());
    assert!(digest.blooms().field("region").is_some());
    let off = s.pruning_digest_with_blooms(0).expect("a digest");
    assert!(off.blooms().is_empty());
    assert_eq!(off, s.pruning_digest().expect("a digest"));
}

#[test]
fn a_deleted_documents_term_stays_in_until_a_merge() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    index(&mut s, "1", r#"{"region":"us"}"#);
    index(&mut s, "2", r#"{"region":"eu"}"#);
    s.refresh().unwrap();
    s.delete("2", &Expect::default()).unwrap();
    s.refresh().unwrap();
    let digest = s.pruning_digest_with_blooms(256).expect("a digest");
    let region = digest.blooms().field("region").expect("filter");
    assert!(region.bloom.may_contain(b"eu"));
}
