# Verified

Emulator, so any timing is provisional.

- AC-1: `outcomes_come_in_item_order_whichever_finished_first` in crates/coordinator/tests/it/fanout.rs and the existing search tests in crates/node/tests/it/prune.rs, which run at the default width and pass unchanged
- AC-2: `the_width_changes_the_depth_of_a_search_and_not_its_requests_or_answer` in crates/node/tests/it/fanout_setting.rs
- AC-3: `the_width_changes_the_depth_of_a_search_and_not_its_requests_or_answer` in crates/node/tests/it/fanout_setting.rs (width 1 is deeper than width 8 under a 20 ms delay on each call)
- AC-4: `the_helper_threads_carry_a_splitting_scope` in crates/coordinator/tests/it/fanout.rs (seen red before the change)

The later default measurement and decision to use 16 are in SPEC.md. Peak memory and thread cost remain unmeasured there; current full qualification is recorded by the relevant PR.

- AC-5: `the_default_width_is_sixteen_and_eight_is_still_available` in crates/node/src/search_fanout.rs tests the actual selector with unset settings, 8, 16 and withdrawal (seen red with the default at 8 and when the override was ignored). `eight_remains_available_and_sixteen_has_fewer_rounds` in crates/node/tests/it/fanout_setting.rs retains real cold 128-shard searches, equal requests and hits, and fewer rounds at 16. The [fixture evidence](../../test-fanout-fixture-measurements.md) explains why exact round-depth equality was replaced by an exact selector check.
