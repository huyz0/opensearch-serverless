# Verified: reclaiming a deleted hybrid index's storage on Rust members

- AC-1: `an_index_is_deleted_only_when_gone_and_tombstoned` and `a_held_copy_of_a_deleted_index_is_dropped_and_of_an_absent_one_closed` (`cargo test -p oss-node --all-features --lib -- stock::data_plane::deleted`), and `a_copy_of_a_deleted_index_is_let_go_of_publishing_nothing_and_owing_no_close` (`-- stock::data_plane::writers::tests::open`). The last was seen red with the drop replaced by a close: the owed close published 13 PUTs. `cargo test -p oss-node --all-features --lib -- stock::data_plane writer::incarnation`: 108 passed.
- AC-2: NOT-RUN: slice b, not built yet.
- AC-3: NOT-RUN: slice c, not built yet.
