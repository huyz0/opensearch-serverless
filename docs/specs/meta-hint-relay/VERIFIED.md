# Verified: meta-hint-relay

- AC-1: `a_hint_round_trips_its_topic` and `a_hint_from_an_older_node_has_no_id_and_no_hops` in crates/transport/src/actions/meta.rs.
- AC-2: `a_new_hint_is_read_and_passed_on_with_one_hop_less` and `a_hint_seen_before_is_neither_read_nor_passed_on_again` in crates/node/src/meta_hint.rs.
- AC-3: `a_hint_with_no_hops_or_no_id_is_read_and_ends_there` in crates/node/src/meta_hint.rs.
- AC-4: `a_topic_this_node_does_not_hold_is_still_passed_on` in crates/node/src/meta_hint.rs.
- AC-5: `a_hint_reaches_nearly_every_node_at_every_size_for_a_bounded_number_of_messages` in crates/node/src/meta_hint/relay.rs (a model of the relay over n nodes, not a live cluster).
- AC-6: `a_small_cluster_is_told_whole_and_a_large_one_a_sample_without_repeats` and `a_hint_is_new_once_and_the_memory_is_bounded` in crates/node/src/meta_hint/relay.rs.

Not covered here: a live multi-node run over RustFS.
