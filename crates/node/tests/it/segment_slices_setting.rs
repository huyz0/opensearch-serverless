//! docs/specs/search-segment-slices: how many slices a long search splits
//! into is a persisted cluster setting, off unless set.

use oss_node::search::fanout_cap::SEGMENT_SLICES;

use crate::prune::{IN, QUIET, node};

// AC-3: unset the search takes one slice; the cluster register's value is
// what the reader is handed at the next search, and clearing it puts it back.
// The reader's slice count is process-wide, and every other test's search in
// this binary hands it 1 (no other test sets the slices). So a count other
// than 1 read right after this node's search is this node's: with the
// setting unset or cleared none may be, and with it at 6 the count is read
// again until no other test's search came between.
#[test]
fn the_cluster_setting_reaches_the_reader_at_each_search() {
    assert_eq!(SEGMENT_SLICES.default(), 1);
    let on = node(false, |_| QUIET);
    let read = || {
        let (body, _) = on.search(IN);
        assert!(body.contains(r#""hits""#), "{body}");
        oss_reader::search_slices::max_slices()
    };
    assert!((0..20).all(|_| read() == 1), "unset hands the reader 1");

    on.set(2, &[(SEGMENT_SLICES.key(), "6")]);
    assert!(
        (0..200).any(|_| read() == 6),
        "the register's 6 reaches the reader"
    );

    on.set(3, &[(SEGMENT_SLICES.key(), "1")]);
    assert!((0..20).all(|_| read() == 1), "clearing it puts 1 back");
}
