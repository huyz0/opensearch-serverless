# Verified: a moving shard is opened before its head changes hands

- AC-1: `a_transfer_names_the_new_owner_at_the_next_term_in_one_read_and_one_swap` in crates/cluster/tests/leases/heads.rs
- AC-2: `a_transfer_leaves_a_head_that_is_not_this_processes_at_that_term` and `a_transfer_that_loses_its_swap_to_a_release_answers_none_and_writes_nothing`, `a_transfer_keeps_the_writers_whose_logs_the_new_owner_reads` and `a_head_naming_a_node_alone_or_handed_to_its_own_node_is_not_transferred` (fails without the node-alone guard) in crates/cluster/tests/leases/heads.rs
- AC-3: `a_prepare_request_round_trips`, `the_first_term_and_generation_zero_round_trip`, `a_term_that_is_not_positive_is_refused_on_read`, `a_negative_generation_is_refused_on_read` and `an_answer_with_both_an_id_and_a_refusal_neither_or_an_empty_id_is_refused` in crates/transport/tests/wire/placement.rs; `a_prepare_answers_this_processes_ephemeral_id_and_remembers_the_term_and_generation`, `a_prepare_expires_and_an_expired_one_does_not_hold_back_an_older_term`, `a_full_set_of_expired_prepares_makes_room`, `prepares_past_the_cap_are_refused_and_a_repeat_is_not`, `a_prepare_naming_a_uuid_past_the_bound_is_refused`, `a_prepare_sent_over_the_transport_reads_the_new_owners_ephemeral_id_or_its_refusal` and `a_node_that_does_not_know_the_prepare_action_refuses_it_and_prepares_nothing` (a Rust server with no handler stands in for a Java node; both answer `ActionNotFoundTransportException`) in crates/node/tests/writer_prepare.rs; `a_refusal_an_unknown_action_and_a_failed_call_are_told_apart` in crates/node/tests/roles/cluster_prepare.rs.
- AC-4: NOT-RUN: slice 3, not built yet.
- AC-5: NOT-RUN: slice 3, not built yet.
- AC-6: NOT-RUN: slice 4, not built yet.
- AC-7: NOT-RUN: slice 4, not built yet.
- AC-8: NOT-RUN: slice 4, not built yet.
