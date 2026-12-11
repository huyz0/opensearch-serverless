# Query insights over the cluster: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator`.

- AC-1: `a_request_round_trips_and_refuses_every_cut`, `a_size_outside_one_to_the_cap_is_refused` and `an_answer_is_a_status_and_a_body_and_refuses_every_cut_and_a_bad_status` (transport, `tests/wire/insights.rs`).
- AC-2: `one_node_answers_for_every_node_and_filters_apply_on_each` (node, `tests/insights_cluster.rs`: a writer and two search nodes, each search node answering for both, three nodes counted, ordered by latency) and `answers_merge_worst_first_cut_to_size_and_keep_their_nodes` (node, `src/insights_merge.rs`).
- AC-3: `one_node_answers_for_every_node_and_filters_apply_on_each` (the opaque id filter answers the other node's records only).
- AC-4: `a_peer_that_fails_is_counted_with_a_reason_and_the_others_answer` and `peers_past_the_overall_time_are_failures_without_being_asked` (node, `src/insights_peers_tests.rs`). Not run: a node that times out over the real transport.
- AC-5: `one_node_answers_for_every_node_and_filters_apply_on_each` (`local=true` answers one node and no nodes member); a peer answers through `InsightsHandler`, which holds no peers. Not run: the setting turned off on a booted node.
- AC-6: `groups_count_sum_and_keep_the_worst_record_of_each_key` (node, `src/insights_merge.rs`) and `one_node_answers_for_every_node_and_filters_apply_on_each` (group by opaque id, and 400 for another value).
- AC-7: `one_node_answers_for_every_node_and_filters_apply_on_each` (the same node ids from the other node).
