# Verified: reclaiming a deleted hybrid index's storage on Rust members

- AC-1: `an_index_is_deleted_only_when_gone_and_tombstoned` and `a_held_copy_of_a_deleted_index_is_dropped_and_of_an_absent_one_closed` (`cargo test -p oss-node --all-features --lib -- stock::data_plane::deleted`); `a_copy_of_a_deleted_index_is_let_go_of_publishing_nothing_and_owing_no_close` and `a_close_owed_from_an_earlier_state_is_forgotten_once_its_index_is_deleted` (`-- stock::data_plane::writers::tests::open`). The first writers test was seen red with the drop replaced by a close (the owed close published 13 PUTs), the second with the forgotten shard not let go of. `cargo test -p oss-node --all-features --lib -- stock:: writer::incarnation`: 400 passed. Clippy clean with all features and with default features (all targets).
- AC-2: NOT-RUN: slice b, not built yet.
- AC-3: NOT-RUN: slice c, not built yet.
