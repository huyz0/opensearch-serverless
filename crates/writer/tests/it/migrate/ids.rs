//! docs/specs/index-migration (AC-7): a resumed migration's sweep pages a
//! target shard's live root documents in `_id` order, with routing and
//! version, across segments and refreshes.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_doc::lucene::decode_id;
use oss_writer::index::{Expect, LiveId, Shard, live_ids_after};
use oss_writer::mapping::{Mapping, ParseOptions};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn ids(page: &[LiveId]) -> Vec<(String, Option<String>, i64)> {
    page.iter()
        .map(|d| {
            (
                decode_id(&d.uid).expect("an id"),
                d.routing.clone(),
                d.version,
            )
        })
        .collect()
}

#[test]
fn pages_hand_each_live_root_once_in_id_order_with_routing_and_version() {
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse_with(
        br#"{"properties":{"kids":{"type":"nested","properties":{"k":{"type":"keyword"}}}}}"#,
        ParseOptions {
            nested: true,
            ..ParseOptions::default()
        },
    )
    .expect("mapping");
    let mut s = Shard::new(&dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
    let e = Expect::default();
    // Two segments: d and b first, then a, c, e and a replaced d.
    s.index("d", br#"{}"#, false, &e).expect("d");
    s.index_routed("b", br#"{"kids":[{"k":"1"}]}"#, Some("r1"), false, &e)
        .expect("b");
    s.refresh().expect("refresh");
    for id in ["a", "c", "e", "x"] {
        s.index(id, br#"{}"#, false, &e).expect(id);
    }
    s.index("d", br#"{"v":2}"#, false, &e).expect("d again");
    s.delete("x", &e).expect("x gone");
    let first = s
        .refreshed_with(|r| live_ids_after(r.expect("a commit"), None, 3))
        .expect("first page");
    assert_eq!(
        ids(&first),
        [
            ("a".to_owned(), None, 1),
            ("b".to_owned(), Some("r1".to_owned()), 1),
            ("c".to_owned(), None, 1),
        ],
        "nested children, the deleted and the replaced are left out"
    );
    let after = first.last().map(|d| d.uid.clone());
    let second = s
        .refreshed_with(|r| live_ids_after(r.expect("a commit"), after.as_deref(), 3))
        .expect("second page");
    assert_eq!(
        ids(&second),
        [("d".to_owned(), None, 2), ("e".to_owned(), None, 1)]
    );
    let after = second.last().map(|d| d.uid.clone());
    let end = s
        .refreshed_with(|r| live_ids_after(r.expect("a commit"), after.as_deref(), 3))
        .expect("last page");
    assert!(end.is_empty());
}

#[test]
fn a_page_cut_per_segment_still_takes_the_first_ids_of_all_of_them() {
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(br#"{"properties":{}}"#).expect("mapping");
    let mut s = Shard::new(&dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
    let e = Expect::default();
    // Three segments with interleaved ids.
    for group in [["a", "d", "g"], ["b", "e", "h"], ["c", "f", "i"]] {
        for id in group {
            s.index(id, br#"{}"#, false, &e).expect(id);
        }
        s.refresh().expect("refresh");
    }
    let mut seen = Vec::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let page = s
            .refreshed_with(|r| live_ids_after(r.expect("a commit"), after.as_deref(), 2))
            .expect("a page");
        assert!(page.len() <= 2);
        let Some(last) = page.last() else {
            break;
        };
        after = Some(last.uid.clone());
        seen.extend(ids(&page).into_iter().map(|(id, ..)| id));
    }
    assert_eq!(seen, ["a", "b", "c", "d", "e", "f", "g", "h", "i"]);
}
