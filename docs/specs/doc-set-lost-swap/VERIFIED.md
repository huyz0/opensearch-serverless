# Verified: a lost swap answer never deletes named content

Tests run in the cloud sandbox (`cargo test -p oss-meta --all-features`, all passed).

- AC-1: `a_document_put_whose_swap_answer_was_lost_keeps_its_content` in crates/meta/tests/it/descriptors/ambiguous_swaps.rs.
- AC-2: `a_document_create_that_finds_its_own_swap_landed_is_done`, `a_fenced_put_that_finds_its_own_swap_landed_is_done` and `an_update_whose_swap_landed_unseen_is_applied_once` in crates/meta/tests/it/descriptors/ambiguous_swaps.rs.
- AC-3: `a_monitor_put_whose_swap_answer_was_lost_is_stored_and_registered` and `a_monitor_create_that_finds_its_own_swap_landed_is_stored` in crates/meta/tests/it/descriptors/ambiguous_swaps.rs.
- AC-4: `a_monitor_put_whose_swap_failed_unapplied_drops_its_body_after_a_read` in crates/meta/tests/it/descriptors/ambiguous_swaps.rs, and `a_put_that_loses_every_attempt_leaves_no_bytes_behind`, `a_put_whose_marker_write_fails_drops_the_bytes_it_wrote` in crates/meta/tests/it/descriptors/doc_sets.rs.
- AC-5: `a_landed_put_over_a_document_says_it_replaced_one` and `a_fenced_put_whose_swap_answer_was_lost_keeps_its_content` in crates/meta/tests/it/descriptors/ambiguous_swaps.rs.
