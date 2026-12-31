//! docs/specs/stock-write-path AC-1, AC-2: a source read ahead against a
//! [`FastPlan`] away from the shard is the document the fast path reads in
//! place, and the fast path admits it only while its plan is current.

use crate::fast_common;

use fast_common::{LOGS, canonical, log, side};
use lucene_store::ByteBuffersDirectory;
use oss_doc::fast::FastIngest;
use oss_doc::lucene::uid;

// AC-1
#[test]
fn a_source_read_ahead_is_the_document_read_in_place() {
    let dir = ByteBuffersDirectory::new();
    let mut s = side(&dir, LOGS);
    let mut path = FastIngest::new();
    let first = log(0);
    s.slow("a", 0, first.as_bytes()).expect("the complete path");
    let plan = path.plan(&s.indexer, &s.mapping).expect("a plan");
    for i in 1..20 {
        let (id, source) = (format!("id{i}"), log(i));
        let key = uid(&id).expect("uid");
        let ahead = plan.prepare(source.as_bytes(), &key).expect("read ahead");
        assert!(
            path.admits(&ahead, &s.indexer),
            "document {i}: the plan is current"
        );
        let here = path
            .prepare(&s.indexer, &s.mapping, source.as_bytes(), &key)
            .expect("read in place");
        let (ahead, here) = (ahead.finish(1, 1, 1), here.finish(1, 1, 1));
        assert_eq!(ahead.len(), here.len());
        for (a, h) in ahead.iter().zip(&here) {
            assert_eq!(canonical(a), canonical(h), "document {i}");
        }
    }
}

// AC-2
#[test]
fn a_source_read_ahead_is_refused_once_the_mapping_or_numbering_changed() {
    let dir = ByteBuffersDirectory::new();
    let mut s = side(&dir, r#"{"properties":{}}"#);
    let mut path = FastIngest::new();
    s.slow("a", 0, br#"{"x":"one"}"#)
        .expect("the complete path");
    let key = uid("b").expect("uid");
    let source = br#"{"x":"two"}"#;

    let plan = path.plan(&s.indexer, &s.mapping).expect("a plan");
    let ahead = plan.prepare(source, &key).expect("read ahead");
    assert!(path.admits(&ahead, &s.indexer), "the control: current");
    // Another document numbers a new field: the plan read before is stale.
    s.slow("c", 1, br#"{"y":"three"}"#)
        .expect("the complete path");
    assert!(
        !path.admits(&ahead, &s.indexer),
        "a field was numbered since"
    );

    let plan = path.plan(&s.indexer, &s.mapping).expect("a plan again");
    let ahead = plan.prepare(source, &key).expect("read ahead");
    assert!(path.admits(&ahead, &s.indexer), "the control: current");
    path.invalidate();
    assert!(
        !path.admits(&ahead, &s.indexer),
        "the mapping changed since"
    );
    // Plans are interned by what they read: an unchanged mapping compiles to
    // the same plan, which reads the source the same way.
    path.plan(&s.indexer, &s.mapping).expect("recompiled");
    assert!(path.admits(&ahead, &s.indexer), "the same plan again");
}

// AC-1: the plan applies the fast path's own source bound.
#[test]
fn a_plan_declines_a_source_over_the_fast_paths_bound() {
    let dir = ByteBuffersDirectory::new();
    let mut s = side(&dir, LOGS);
    let mut path = FastIngest::new();
    s.slow("a", 0, log(0).as_bytes())
        .expect("the complete path");
    let plan = path.plan(&s.indexer, &s.mapping).expect("a plan");
    let big = format!(r#"{{"message":"{}"}}"#, "w ".repeat(600 * 1024));
    let key = uid("b").expect("uid");
    assert!(plan.prepare(big.as_bytes(), &key).is_none());
    assert!(
        path.prepare(&s.indexer, &s.mapping, big.as_bytes(), &key)
            .is_none()
    );
}
