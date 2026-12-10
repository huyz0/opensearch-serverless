# Verified: per-node GC

Tests in crates/node/src/node_gc_tests.rs run the pass over fakes; the boot test is crates/node/tests/ebs_node_gc_boot.rs.

- AC-1: MET. `a_held_index_deleted_is_let_go_at_the_next_pass_and_its_lines_removed` in crates/node/src/node_gc_tests.rs; `a_running_holder_lets_a_deleted_indexs_copies_go_at_its_next_pass` in crates/node/tests/ebs_node_gc_boot.rs (two booted nodes, red when the watch is never installed).
- AC-2: MET. `a_shard_being_answered_is_kept_and_let_go_at_a_later_pass` in crates/node/src/node_gc_tests.rs (red with the release unguarded); `a_deleted_indexs_shard_is_let_go_unless_answered_since_the_look_up` in crates/node/src/local_copy/tests/shed.rs.
- AC-3: MET. `a_node_holding_nothing_reads_nothing_and_an_idle_pass_looks_nothing_up` in crates/node/src/node_gc_tests.rs.
- AC-4: MET. `a_settings_update_is_looked_up_once_and_kept_and_a_recreated_name_is_let_go` in crates/node/src/node_gc_tests.rs.
- AC-5: MET. `a_newly_held_name_is_looked_up_once_and_a_delete_after_the_marks_is_seen` in crates/node/src/node_gc_tests.rs (red with the newly-held rule removed, and widened to every new name).
- AC-6: MET. `dropped_changes_look_up_every_name_of_the_stripe_the_rest_at_the_next_pass` in crates/node/src/node_gc_tests.rs (red with dropped changes unseen, with no cap, and with names resolved past the cap looked up again).
- AC-7: MET. `a_pending_delete_with_a_live_descriptor_is_looked_up_on_a_backoff` in crates/node/src/node_gc_tests.rs (red with no backoff); `a_delete_pending_before_the_marks_is_looked_up_at_the_first_pass` (red when a pending delete needs a backoff entry to be due, and when backoffs outlive held names).
- AC-8: MET. `a_failed_read_keeps_every_shard_and_the_mark_for_the_next_pass` in crates/node/src/node_gc_tests.rs (red with marks always advancing); `the_start_check_keeps_what_it_cannot_decide_or_an_index_still_uses` in crates/node/src/ebs_drain/tests/wiring.rs.
- AC-9: MET. `a_prune_removes_the_lines_of_shards_no_longer_held_and_writes_nothing_else` and `a_confirmation_added_while_the_prune_decides_keeps_its_line` in crates/cluster/tests/holdings/prune.rs (the second red when the prune decides outside the record's lock); the pass's removes in `a_held_index_deleted_is_let_go_at_the_next_pass_and_its_lines_removed` and `a_running_holder_lets_a_deleted_indexs_copies_go_at_its_next_pass`; the start's release in `a_holder_restarted_after_its_index_was_deleted_lets_its_copies_go` in crates/node/tests/ebs_repair_walk_boot.rs.
- AC-10: MET. `unnamed_shards_are_kept_and_counted_and_off_runs_nothing` in crates/node/src/node_gc_tests.rs; `the_start_check_finds_shards_of_gone_indices_with_one_read_an_index` in crates/node/src/ebs_drain/tests/wiring.rs.
- AC-11: MET. `unnamed_shards_are_kept_and_counted_and_off_runs_nothing` and `the_interval_follows_the_register_and_zero_turns_it_off` in crates/node/src/node_gc_tests.rs.
- AC-12: PARTLY MET. The counters in `a_running_holder_lets_a_deleted_indexs_copies_go_at_its_next_pass` in crates/node/tests/ebs_node_gc_boot.rs (passes, released, lines_removed in node stats). NOT-RUN: the request-budget rows (GC-iii).
