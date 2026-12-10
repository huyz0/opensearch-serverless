# Verified: EBS cost meter

Each test named was seen red under a planted fault.

- AC-1: MET. `every_call_is_counted_once_by_kind_failures_too_and_answered_unchanged` in crates/blob/src/state/metered_tests.rs (500 random calls over a store failing every third call, swaps and deletes from the generation each store holds: counts per kind equal calls issued and each answer, applied or not, failed or not, equals the unwrapped store's; red with a delete not counted, and with a create's value changed) and `metered_state_over_a_shared_store_passes` in crates/blob/tests/state_conformance.rs (the conformance kit over the wrapper; red with a swap's value cut).
- AC-2: NOT-RUN: CM-ii.
- AC-3: NOT-RUN: CM-iii.
- AC-4: NOT-RUN: CM-iv.
- AC-5: MET. `scripts/selftest-checks.py` plants an objective ending in an unknown unit and one with no unit segment and sees check-budgets fail on each; `scripts/check-budgets.py` passes on the table today.
- AC-6: PARTLY MET. `an_epoch_open_costs_its_register_operations_and_an_append_none` in crates/writer/tests/it/quorum_log.rs spends rows ebs.quorum_log.open_epoch.state_ops (2) and ebs.quorum_log.append.state_ops (0). NOT-RUN: the cross-zone and disk rows (CM-ii, CM-iii).
- AC-7: NOT-RUN: CM-v.
- AC-8: NOT-RUN: CM-v.
- AC-9: MET for CM-i: no request path changed; `scripts/check-budgets.py` passes every row.
- AC-10: NOT-RUN: CM-ii.
