# Stock shard lifecycle: verified

2026-12-25, on the branch of its PR.

- AC-1: `every_recorded_row_decodes_and_re_encodes` in crates/stock-wire/tests/shard_lifecycle/main.rs passes over the 19 rows of crates/stock-wire/tests/fixtures/shard-lifecycle.txt, which `ShardLifecycleRecordings.java` wrote against the 3.10.0 jars of the rig's min distribution (target/stock-rig/install/min-3.10.0/lib), checking each read back by Java to the same bytes. `a_java_failure_reads_with_its_message_and_cause`, `gateway_requests_read_their_shards`, `a_batch_answer_carries_a_null_per_shard` and `store_answers_a_rust_node_writes_are_what_java_writes` pass.
- AC-2: `the_reports_a_rust_node_sends_are_what_java_writes`, `started_shard_answers_a_rust_node_writes_are_what_java_writes`, `a_batch_answer_carries_a_null_per_shard` and `store_answers_a_rust_node_writes_are_what_java_writes` pass, with the answering node, the checkpoint files and the batch lists built in Rust; the primary term of 5,000,000,000 and the file of 3,000,000,000 bytes pin the vlongs. Before the recorder registered the server exceptions, Java wrote the stack-frameless failure as a `NotSerializableExceptionWrapper` (id 62) and the stack-frameless comparison would have failed; with the registry it writes id 68, as Rust does.
- AC-3: in crates/stock-wire/tests/shard_lifecycle/live.rs, `recorded_shard_started_reports_decode_and_are_answered_empty` (7 reports) and `recorded_store_listings_decode_and_answer_what_was_asked` (1 listing) pass.
- AC-4: `every_prefix_is_refused_and_no_byte_change_panics` passes; `a_declared_count_never_reserves_past_what_decodes` in crates/stock-wire/tests/shard_lifecycle_alloc.rs passes, and was seen red with the started batch's reservation set to the declared count (47,185,947 bytes allocated for a 1 MiB message); with the unit tests `a_batch_request_round_trips_and_bounds_its_count` and `a_shard_request_refuses_trailing_bytes` (src/gateway/mod.rs) and `a_started_entry_round_trips_and_refuses_trailing_bytes`, `a_negative_primary_term_is_not_written` and `a_failed_entry_carries_an_optional_exception` (src/cluster_shard/mod.rs).
- AC-5: `scripts/tree-checks.sh` passes; the largest new source file is 341 lines (src/gateway/store.rs); `cargo clippy -p oss-stock-wire --all-targets -- -D warnings` is clean.

## Part 2a

2026-12-25, on the branch of its PR, with `cargo test -p oss-node --all-features --lib -- data_plane committed` (15 pass). Two independent reviews of the first version found the failure report's term, the started resend, active copies not held and relocation targets wrong against the 3.10.0 Java; each is fixed and has a test.

- AC-6: `an_assigned_primary_is_opened_and_reported_started_with_each_new_state` passes over the recorded single-node 3.10.0 state holding the logs index, decoding each report the recording manager received.
- AC-7: `a_refused_open_is_failed_with_term_zero_and_resent_until_the_table_drops_it` and `no_bucket_fails_every_copy_by_name` pass; the first was seen red with the copy's own term in the failure report.
- AC-8: `an_unsent_report_is_owed_until_sent`, `with_no_manager_nothing_is_reported_until_one_is_elected`, `a_replica_is_promoted_a_demoted_primary_failed_and_a_moved_copy_closed`, `an_active_copy_not_held_is_failed_without_opening_it` and `a_relocation_onto_the_member_is_failed_by_name` pass.
- AC-9: `peer_recovery_is_refused_by_name`, `the_thread_acts_only_on_its_leaders_states_retries_and_closes_at_stop`, `a_newer_state_wakes_a_waiter`, `following_and_closing_are_changes` and `an_empty_slot_waits_to_its_deadline` pass.
- AC-10: `scripts/tree-checks.sh` passes; `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` is clean.

## Part 2b-1

2026-12-25, on the branch of its PR, with `cargo test -p oss-node --all-features --lib -- projection` (11 pass) and `cargo test -p oss-node --all-features --lib stock::` (147 pass).

- AC-11: `a_marked_index_is_served_as_its_descriptor` and `split_settings_are_left_out_and_ebs_is_its_own_format` pass over the recorded single-node 3.10.0 state with the logs index marked; the second was seen red with the split filter removed.
- AC-12: `a_generation_moves_only_with_the_descriptor_and_is_never_reused`, `every_write_is_refused_as_denied`, `an_index_whose_record_failed_is_left_out_by_name` and `a_listing_pages_through_the_projected_names` pass; the generation test was seen red with the unchanged-source skip removed.
- AC-13: `a_routed_index_carries_the_routing_shards_stock_routes_by`, `a_closed_index_is_served_closed_and_reopened_open`, `every_descriptor_change_is_recorded_in_its_change_stripe`, `a_stripe_keeps_only_the_last_changes` and `a_later_projection_never_reuses_an_earlier_ones_generation` pass; each of the first four was seen red with its fix removed (routing keys, closed flag, stripe writes, stripe trimming).

## Part 2b-2

2026-12-25, on the branch of its PR, with `cargo test -p oss-node --all-features --lib stock::` (156 pass) and clippy with `-D warnings` clean.

- AC-14: `a_member_serving_a_mode_reads_its_object_store_under_its_own_id`, `what_a_member_does_not_run_is_refused_by_name`, `a_bucket_enrols_the_members_lease_and_writes_nothing_else`, `an_earlier_processs_epochs_are_kept_and_the_next_one_taken` and `the_lease_renews_when_due_and_lets_go_through_its_releaser` pass, the bucket tests over the in-process S3 emulator.
- AC-15: `only_a_listed_member_following_the_states_manager_holds`, `the_lease_is_renewed_only_while_held_and_let_go_once_when_not`, `a_revoked_lease_lets_go_of_the_shards` and `a_member_serving_a_mode_enrols_its_lease_under_its_name` pass; the fence tests were seen red with a renewal while not held, with no release on leaving, and with the listed check removed.

## Part 2b-3a

2026-12-25, on the branch of its PR.

- AC-16: the four tests of `crates/node/tests/writer_close_shard.rs` pass (`cargo test -p oss-node --all-features --test writer_close_shard`), the first seen red with the head kept and the asleep one with the asleep path removed; `a_closed_shard_writes_its_staged_commit_to_the_register_before_giving_its_head_back` passes; the handler tests in `crates/node/tests/roles/bulk_handler.rs` and `crates/node/tests/server/read_forward.rs` pass unchanged (6 and 7), as do the lib tests filtered by the handlers' module names and forwarding (18).

## Part 2b-3b

2026-12-25, on the branch of its PR, with `cargo test -p oss-node --all-features --lib -- stock::` (202 pass) and clippy with `-D warnings` clean.

- AC-17: the five writers tests pass over the in-process S3 emulator. They were seen red six ways: with the fence's holding left out of the writers' standing, with a kept close not owed, with a promotion that does not hold the shard, with the assigned-primary gate removed (a replica get took the head), with no revocation of a departed holder, with owed closes tried at every wake, and with every holder treated as departed (a listed holder revoked). After a takeover the old writer's write is refused and never reaches the new one. `the_lease_renews_when_due_and_lets_go_through_its_releaser` passes with the holding flag asserted.

## Part 2b-3c

2026-12-25, on the branch of its PR.

- AC-18: `a_replica_searches_what_its_primary_published`, `every_copy_sees_each_refresh_not_only_the_first`, `a_copy_reads_its_register_once_an_interval_and_only_where_its_writer_is_not` pass over the in-process S3 emulator (`cargo test -p oss-node --all-features --lib -- stock::data_plane::writers`, 8 pass; `a_refresh_interval_is_read_as_stock_writes_it` now in `refresh.rs`). They were seen red seven ways: with a register read on every search, with the reader's open shard kept after a close,: with the incarnation check removed, with no commit sink, with no register read for a replica, with a missing shard mapped to an illegal argument, and with the query's reservation kept as the result's.
- AC-19: `a_member_answers_its_in_sync_copy_primary_where_its_writer_holds_it`, `a_member_answers_each_mode_it_serves`, `what_the_member_cannot_open_is_answered_as_held_nowhere`, `each_shard_is_answered_once_and_every_store_listing_is_empty`, `a_member_whose_state_may_be_behind_refuses_so_it_is_asked_again` and `a_request_that_does_not_decode_is_refused` pass (`cargo test -p oss-node --all-features --lib -- stock::data_plane::gateway`, 6 pass), and `a_primary_opens_writes_and_closes_and_the_promoted_copy_reads_every_write` passes over the in-process S3 emulator. They were seen red ten ways: with a batch shard answered twice, with the marker check removed, with the uuid check removed, with another uuid answered as held nowhere, with the routed copy ignored, with primary always false, with the writers never saying they write, with every mode served, with a missing index answered as held nowhere, and with the routing table required.
- AC-20: `every_copy_sees_each_refresh_not_only_the_first`, `only_a_primary_open_here_is_refreshed_and_never_by_opening_it`, `an_assigned_primary_is_opened_and_reported_started_with_each_new_state`, `the_thread_acts_only_on_its_leaders_states_retries_and_closes_at_stop`, `a_state_whose_steps_a_stop_cut_short_is_not_settled` and `the_version_only_rises_and_a_panicking_listener_is_dropped` pass (`cargo test -p oss-node --all-features --lib -- stock::data_plane`, 45 pass, over the in-process S3 emulator). They were seen red seven ways: with the held copies' refresh not reaching the engine, with the settled version set before the state's steps, with the uuid check removed from the writers' refresh, with a copy not assigned here refreshed through the writer, with the refresh going through the writer's opening refresh, with a stop's state settled, and with a lower version recorded.
- AC-21: `another_member_takes_a_head_of_a_restarted_members_old_process` and `a_restarted_member_takes_back_its_old_processs_head` pass over the in-process S3 emulator (`cargo test -p oss-node --all-features --lib -- restart_tests`, 2 pass). The first was seen red with the liveness oracle no longer treating a lease of a later process as superseding the head's; the second with the head store not naming this node's own old process as a writer when it takes its head.
- AC-22: `a_copy_counts_its_commits_documents_and_keeps_no_store`, `a_promoted_copy_never_counts_what_it_read_as_a_replica` and `an_assigned_primary_is_opened_and_reported_started_with_each_new_state` pass (`cargo test -p oss-node --all-features --lib -- stock::data_plane`, 49 pass, over the in-process S3 emulator), and `files_group_into_their_segments` passes (`cargo test -p oss-meta --lib commit_segments`). They were seen red eight ways: with the held copies' statistics not reaching the engine, with a replica's read commit not counted, with the reserved size at 0, with the uuid check removed, with a closed copy's count kept, with a promoted primary falling back to its replica-era count, with the store section always answered, and with the commit's bytes in place of its segments'.
- AC-23: `an_ebs_copy_with_rust_nodes_in_fewer_than_three_zones_fails_saying_so` and `ebs_refuses_fewer_than_three_zones_naming_them` pass (`cargo test -p oss-node --all-features --lib -- stock::data_plane`, 51 pass, over the in-process S3 emulator). They were seen red three ways: with the ebs check skipped at open, with nodes not serving ebs counted, and with two zones enough.
