//! docs/specs/search-segment-slices: how many slices a long search splits
//! into is a persisted cluster setting, off unless set.

use oss_node::search::fanout_cap::SEGMENT_SLICES;

use crate::prune::{IN, QUIET, node};

// AC-3: unset the search takes one slice; the cluster register's value is
// what the reader is handed at the next search, and clearing it puts it back.
// One test: the reader's slice count is process-wide.
#[test]
fn the_cluster_setting_reaches_the_reader_at_each_search() {
    assert_eq!(SEGMENT_SLICES.default(), 1);
    let on = node(false, |_| QUIET);
    let (body, _) = on.search(IN);
    assert!(body.contains(r#""hits""#), "{body}");
    assert_eq!(oss_reader::search_slices::max_slices(), 1);

    on.set(2, &[(SEGMENT_SLICES.key(), "6")]);
    let (body, _) = on.search(IN);
    assert!(body.contains(r#""hits""#), "{body}");
    assert_eq!(oss_reader::search_slices::max_slices(), 6);

    on.set(3, &[(SEGMENT_SLICES.key(), "1")]);
    on.search(IN);
    assert_eq!(oss_reader::search_slices::max_slices(), 1);
}
