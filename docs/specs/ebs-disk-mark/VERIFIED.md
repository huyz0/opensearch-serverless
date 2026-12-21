# Verified: a node whose disk is gone answers not ready

Tests: `cargo test -p oss-node --all-features --lib disk_mark lifecycle` and `cargo test -p oss-node --all-features --test ebs_disk_mark_boot`. Planted faults: the probe never recording a lost disk failed `a_node_whose_disk_mark_is_gone_answers_not_ready_until_it_reads_back` and `a_lease_loses_search_while_the_disk_mark_is_lost_and_keeps_the_rest`; one failed read counting as lost failed `a_mark_that_fails_to_read_counts_as_lost_only_after_three_in_a_row`.

- AC-1: `a_claim_writes_a_mark_once_and_reads_it_back_after` (crates/node/src/lifecycle/disk_mark.rs).
- AC-2: `a_mark_is_lost_once_its_disk_is_gone_or_another` and `a_mark_that_fails_to_read_counts_as_lost_only_after_three_in_a_row` (crates/node/src/lifecycle/tests.rs); the booted test also removes the whole directory and recreates it empty.
- AC-3: `a_node_whose_disk_mark_is_gone_answers_not_ready_until_it_reads_back` (crates/node/tests/ebs_disk_mark_boot.rs).
- AC-4: `a_lease_loses_search_while_the_disk_mark_is_lost_and_keeps_the_rest` (crates/node/src/lifecycle/tests.rs).
- AC-5: `a_node_without_local_copies_marks_nothing_and_stays_ready`.
