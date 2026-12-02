# Verified: meta-hint-repair

- AC-1: `a_digest_round_trips_and_a_bad_one_is_refused` in crates/transport/src/actions/meta.rs.
- AC-2: `a_node_reads_exactly_the_topics_a_peer_has_applied_more_of` in crates/node/src/meta_hint/digest.rs.
- AC-3: `a_digest_lists_each_tracked_topic_and_tracking_is_bounded` in crates/node/src/meta_hint/digest.rs.
- AC-4: `a_handler_answers_what_it_had_and_then_reads_what_the_peer_has_more_of` in crates/node/src/meta_hint/digest.rs.
- AC-5: `a_node_that_missed_the_hint_reads_a_change_a_peer_has_applied` in crates/node/tests/server/meta_repair.rs. Seen failing first: with the probe interval at an hour the slow node never learns it (30 s timeout).
- AC-6: `what_cannot_be_used_is_refused_by_name` in crates/node/src/boot/config/tests.rs.

Not covered here: a live multi-node run over RustFS, and convergence time (the 23-round figure is arithmetic).
- AC-7: `a_change_one_node_has_reaches_all_ten_thousand_in_few_probe_rounds` in crates/node/src/meta_hint/digest.rs (a model of the probes, not a live cluster; 12 rounds seen at 10,000 nodes).
