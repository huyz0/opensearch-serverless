//! docs/specs/prune-field-bounds AC-2: keyword bounds and absent fields of a shard's commit.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::Digested;
use std::sync::Arc;

use oss_writer::index::{Expect, MergeGate, MergeGuard, MergeSettings, Shard};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &[u8] = br#"{"properties":{
    "k":{"type":"keyword"},"long_k":{"type":"keyword"},"unused_k":{"type":"keyword"},
    "unused_n":{"type":"long"},"n":{"type":"long"},"title":{"type":"text"},
    "o":{"properties":{"inner":{"type":"keyword"}}},"unused_o":{"properties":{"inner":{"type":"keyword"}}},
    "dv_only":{"type":"keyword","index":false},"a":{"type":"alias","path":"k"}}}"#;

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
fn keyword_bounds_span_every_segment_and_absent_fields_are_the_unheld_ones() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let long = "z".repeat(40);
    index(
        &mut s,
        "1",
        r#"{"k":"mango","n":1,"title":"a b","o":{"inner":"q"},"dv_only":"x"}"#,
    );
    s.refresh().unwrap();
    index(
        &mut s,
        "2",
        &format!(r#"{{"k":"apple","long_k":"{long}"}}"#),
    );
    index(&mut s, "3", r#"{"k":["zebra","kiwi"]}"#);
    s.refresh().unwrap();
    let digest = s.pruning_digest().expect("a digest");
    let bounds = digest.bounds();
    let k = bounds.keyword("k").expect("k bound");
    assert_eq!((k.min.as_str(), k.max.as_str()), ("apple", "zebra"));
    assert_eq!(bounds.keyword("o.inner").unwrap().min, "q");
    assert!(
        bounds.keyword("long_k").is_none(),
        "a bound over 32 bytes has no entry"
    );
    assert!(bounds.keyword("unused_k").is_none());
    for absent in ["unused_k", "unused_n", "unused_o.inner"] {
        assert!(bounds.is_absent(absent), "{absent} {:?}", bounds.absent());
    }
    for held in ["k", "long_k", "n", "title", "o.inner", "dv_only"] {
        assert!(!bounds.is_absent(held), "{held}");
    }
    // An alias is not a Lucene field of its own: never claimed absent.
    assert!(!bounds.is_absent("a"));
}

#[test]
fn a_commit_with_no_documents_has_every_mapped_field_absent() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    index(&mut s, "1", r#"{"title":"x"}"#);
    s.refresh().unwrap();
    let bounds = s.pruning_digest().expect("a digest").bounds().clone();
    assert!(bounds.is_absent("k") && bounds.is_absent("n") && !bounds.is_absent("title"));
    assert!(bounds.keywords().is_empty());
}

struct Open;

impl MergeGate for Open {
    fn try_start(&self, _: u64) -> Option<Box<dyn MergeGuard>> {
        Some(Box::new(()))
    }
}

/// A delete between publishes never narrows the bounds, and a merge that
/// drops the deleted document's terms keeps every live term inside them.
#[test]
fn a_delete_and_a_merge_between_publishes_keep_every_live_term_inside_the_bounds() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir).with_merging(
        MergeSettings {
            segments_per_tier: 2,
            max_merge_at_once: 2,
            max_merged_segment_bytes: 64 << 20,
        },
        Arc::new(Open),
    );
    index(&mut s, "low", r#"{"k":"aardvark"}"#);
    s.refresh().unwrap();
    index(&mut s, "high", r#"{"k":"zebra"}"#);
    s.refresh().unwrap();
    s.delete("low", &Expect::default()).unwrap();
    s.refresh().unwrap();
    let after_delete = s.pruning_digest().expect("a digest");
    let k = after_delete.bounds().keyword("k").expect("k bound");
    assert!(
        k.min.as_str() <= "zebra" && k.max.as_str() >= "zebra",
        "{k:?}"
    );
    for i in 0..8 {
        index(&mut s, &format!("m{i}"), &format!(r#"{{"k":"mid{i}"}}"#));
        s.refresh().unwrap();
        let digest = s.pruning_digest().expect("a digest");
        let k = digest.bounds().keyword("k").expect("k bound");
        for live in ["zebra", &format!("mid{i}")] {
            assert!(
                k.min.as_str() <= live && live <= k.max.as_str(),
                "{live} outside {k:?}"
            );
        }
        assert!(!digest.bounds().is_absent("k"));
    }
}
