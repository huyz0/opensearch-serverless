//! docs/specs/dynamic-mapping-durable: what a shard's writes add to its mapping.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_writer::index::{DEFERRED_MARK, Expect, GROWTH_MARK, Refused, Shard, Written};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

// docs/specs/dynamic-mapping-durable AC-1
#[test]
fn a_shard_hands_over_what_its_writes_added_to_the_mapping() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    s.index("a", br#"{"n":1}"#, false, &Expect::default())
        .unwrap();
    assert!(s.take_growth().is_none(), "n was mapped already");
    s.index("b", br#"{"t":"x"}"#, false, &Expect::default())
        .unwrap();
    s.index("c", br#"{"u":true}"#, false, &Expect::default())
        .unwrap();
    let grown = s.take_growth().expect("two fields were added").to_json();
    assert!(grown.contains(r#""t":{"type":"text""#), "{grown}");
    assert!(grown.contains(r#""u":{"type":"boolean""#), "{grown}");
    assert!(!grown.contains(r#""n":"#), "{grown}");
    assert!(s.take_growth().is_none(), "taken once");
}

// docs/specs/stock-shard-actions AC-18
#[test]
fn a_gated_shard_stops_at_an_update_the_gate_does_not_hold_and_takes_the_gate_s_mapping_once_held()
{
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let held = Arc::new(AtomicBool::new(false));
    let asked = Arc::clone(&held);
    // The cluster maps `t` as a keyword: the shard takes that, not the
    // text its own parse gave the field.
    let cluster = Arc::new(
        Mapping::parse(br#"{"properties":{"n":{"type":"integer"},"t":{"type":"keyword"}}}"#)
            .expect("mapping"),
    );
    s.set_growth_gate(Arc::new(move |update: &Mapping| {
        assert!(update.to_json().contains(r#""t":"#) || update.to_json().contains(r#""v":"#));
        asked.load(Ordering::SeqCst).then(|| Arc::clone(&cluster))
    }));
    s.begin_group();
    let first = s.index("a", br#"{"n":1}"#, false, &Expect::default());
    assert_eq!(first.unwrap().seq_no, 0, "a mapped field passes the gate");
    let refused = reason(s.index("b", br#"{"t":"x"}"#, false, &Expect::default()));
    let update = refused.strip_prefix(GROWTH_MARK).expect(&refused);
    assert!(update.contains(r#""t":{"type":"text""#), "{update}");
    assert!(!s.mapping().to_json().contains(r#""t":"#), "not taken");
    assert!(s.take_growth().is_none(), "nothing to hold");
    for later in [
        s.index("c", br#"{"n":2}"#, false, &Expect::default()),
        s.delete("a", &Expect::default()),
    ] {
        assert_eq!(reason(later), DEFERRED_MARK, "the group waits, in order");
    }
    assert_eq!(s.max_seq_no(), 0, "no refused write took a sequence number");
    s.begin_group();
    let refused = reason(s.index("b", br#"{"t":"x"}"#, false, &Expect::default()));
    assert!(refused.starts_with(GROWTH_MARK), "{refused}");
    s.begin_group();
    held.store(true, Ordering::SeqCst);
    assert_eq!(
        s.index("b", br#"{"t":"x"}"#, false, &Expect::default())
            .unwrap()
            .seq_no,
        1
    );
    assert!(
        s.mapping().to_json().contains(r#""t":{"type":"keyword""#),
        "{}",
        s.mapping().to_json()
    );
    assert!(s.take_growth().is_none(), "the cluster holds it already");
    // A new field beside one the cluster holds still stops the group.
    s.begin_group();
    let refused = reason(s.index("d", br#"{"t":"y","v":true}"#, false, &Expect::default()));
    let update = refused.strip_prefix(GROWTH_MARK).expect(&refused);
    assert!(
        update.contains(r#""v":"#) && !update.contains(r#""t":"#),
        "{update}"
    );
    s.begin_group();
    assert_eq!(s.delete("a", &Expect::default()).unwrap().seq_no, 2);
}

fn reason(result: Result<Written, Refused>) -> String {
    match result {
        Err(Refused::Mapping(e)) => e.reason,
        other => panic!("{other:?}"),
    }
}

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    Shard::new(dir, w, mapping, 3, Box::new(|| 0)).expect("shard")
}
