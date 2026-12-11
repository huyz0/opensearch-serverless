# Query insights over the cluster: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator`.

- AC-1: `a_request_round_trips_and_refuses_every_cut`, `a_size_outside_one_to_the_cap_is_refused` and `an_answer_is_a_status_and_a_body_and_refuses_every_cut_and_a_bad_status` (transport, `tests/wire/insights.rs`).
- AC-2: `one_node_answers_for_every_node_and_filters_apply_on_each` (node, `tests/insights_cluster.rs`: a writer and two search nodes, each search node answering for both, three nodes counted, ordered by latency) and `answers_merge_worst_first_cut_to_size_and_keep_their_nodes` (node, `src/insights_merge.rs`).
- AC-3: `one_node_answers_for_every_node_and_filters_apply_on_each` (the opaque id filter answers the other node's records only, also with size 1) and `a_filter_is_applied_before_the_answer_is_cut_to_size` (node, `src/insights_tests.rs`). The tenant filter is not run end to end: the rig has no tenant naming.
- AC-4: `a_peer_that_fails_is_counted_with_a_reason_and_the_others_answer` and `nothing_is_asked_past_the_deadline_and_a_peer_is_asked_for_no_more_than_is_left` (node, `src/insights_peers_tests.rs`). `one_slow_peer_does_not_hold_the_healthy_ones_behind_it`, `a_deadline_reached_midway_fails_the_peers_not_yet_started` and `only_the_best_records_asked_for_are_held` (same file). Not run: a node that times out over the real transport, and a Java peer's unknown-action error.
- AC-5: `one_node_answers_for_every_node_and_filters_apply_on_each` (`local=true` answers one node and no nodes member); a peer answers through `InsightsHandler`, which holds no peers. `the_cluster_setting_off_answers_this_node_alone` (node, `tests/insights_cluster.rs`: the setting off in the cluster register before the nodes start).
- AC-6: `groups_count_sum_and_keep_the_worst_record_of_each_key` (node, `src/insights_merge.rs`) and `one_node_answers_for_every_node_and_filters_apply_on_each` (group by opaque id, and 400 for another value).
- AC-7: `one_node_answers_for_every_node_and_filters_apply_on_each` (the same node ids from the other node).
- AC-8: `a_third_cluster_wide_answer_is_refused_and_a_finished_one_gives_its_place_back` (node, `src/insights_cluster.rs`) and `an_answer_body_past_the_cap_is_refused_on_read_too` (transport, `tests/wire/insights.rs`).
- Store requests: none by construction (peers come from held leases); no test counts them.
