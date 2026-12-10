# Verified: EBS cost meter

Each test named was seen red under a planted fault.

- AC-1: MET. `every_call_is_counted_once_by_kind_failures_too_and_answered_unchanged` in crates/blob/src/state/metered_tests.rs (500 random calls over a store failing every third call, swaps and deletes from the generation each store holds: counts per kind equal calls issued and each answer, applied or not, failed or not, equals the unwrapped store's; red with a delete not counted, and with a create's value changed) and `metered_state_over_a_shared_store_passes` in crates/blob/tests/state_conformance.rs (the conformance kit over the wrapper; red with a swap's value cut).
- AC-2: MET. `an_answered_call_tells_its_request_and_answer_frames_with_the_peers_zone` and `a_call_failing_before_writing_tells_nothing_and_after_tells_its_request` in crates/transport/tests/wire/tap.rs (red with the frame bytes zeroed); `bytes_count_by_the_peers_zone_against_the_nodes_and_by_action` and `actions_past_the_table_count_under_other_and_totals_stay_exact` in crates/node/src/cost_tap_tests.rs (paths, actions, the overflow slot past 64; the tap holds no lock, by reading); the node rows below red with the peer zone dropped in `Client::call`.
- AC-3: NOT-RUN: CM-iii.
- AC-4: NOT-RUN: CM-iv.
- AC-5: MET. `scripts/selftest-checks.py` plants an objective ending in an unknown unit and one with no unit segment and sees check-budgets fail on each; `scripts/check-budgets.py` passes on the table today.
- AC-6: PARTLY MET. `an_epoch_open_costs_its_register_operations_and_an_append_none` in crates/writer/tests/it/quorum_log.rs spends rows ebs.quorum_log.open_epoch.state_ops (2) and ebs.quorum_log.append.state_ops (0). `an_append_to_a_replica_in_another_zone_costs_its_frame_bytes_between_zones` in crates/node/tests/ebs_quorum_log_boot.rs spends ebs.quorum_log.append.cross_zone_bytes (max 4400) and `a_confirmation_asked_of_a_holder_in_another_zone_costs_its_frame_bytes_between_zones` in crates/node/tests/ebs_copy_confirm_boot.rs spends ebs.copy_confirm.ask.cross_zone_bytes (max 300); red with the zone dropped, and the confirmation row red with the answer counted twice. NOT-RUN: the disk row (CM-iii).
- AC-7: NOT-RUN: CM-v.
- AC-8: NOT-RUN: CM-v.
- AC-9: MET for CM-i: no request path changed; `scripts/check-budgets.py` passes every row.
- AC-10: MET. `the_tap_costs_per_call_measured` in crates/node/src/cost_tap_tests.rs (222 ns a call) and `loopback_calls_with_and_without_a_tap_measured` in crates/transport/tests/wire/tap.rs (71.8 µs without, 72.6 µs with), both ignored, run with `--release -- --ignored --nocapture` in this sandbox: about 0.3% of a loopback call, negligible, no setting. Provisional.
