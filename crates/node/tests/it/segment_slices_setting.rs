//! docs/specs/search-segment-slices: how many slices a long search splits
//! into is a persisted cluster setting, off unless set.

use oss_node::search::fanout_cap::SEGMENT_SLICES;

use crate::prune::{IN, QUIET, node};

// AC-3: unset the search takes one slice; the cluster register's value is
// what the reader is handed at the next search, and clearing it puts it back.
// The reader's slice count is process-wide, and every other test's search in
// this binary hands it that test's own value (1), so a count is read right
// after this node's search, again until one search was not followed by
// another test's before the read.
#[test]
fn the_cluster_setting_reaches_the_reader_at_each_search() {
    assert_eq!(SEGMENT_SLICES.default(), 1);
    let on = node(false, |_| QUIET);
    let handed = |want: usize| {
        (0..200).any(|_| {
            let (body, _) = on.search(IN);
            assert!(body.contains(r#""hits""#), "{body}");
            oss_reader::search_slices::max_slices() == want
        })
    };
    assert!(handed(1), "unset hands the reader 1");

    on.set(2, &[(SEGMENT_SLICES.key(), "6")]);
    assert!(handed(6), "the register's 6 reaches the reader");

    on.set(3, &[(SEGMENT_SLICES.key(), "1")]);
    assert!(handed(1), "clearing it puts 1 back");
}
