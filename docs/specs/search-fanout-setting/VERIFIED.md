# Verified

Emulator, so any timing is provisional.

- AC-1: `outcomes_come_in_item_order_whichever_finished_first` in crates/coordinator/tests/it/fanout.rs and the existing search tests in crates/node/tests/it/prune.rs, which run at the default width and pass unchanged
- AC-2: `the_width_changes_the_depth_of_a_search_and_not_its_requests_or_answer` in crates/node/tests/it/fanout_setting.rs
- AC-3: `the_width_changes_the_depth_of_a_search_and_not_its_requests_or_answer` in crates/node/tests/it/fanout_setting.rs (width 1 is deeper than width 8 under a 20 ms delay on each call)
- AC-4: `the_helper_threads_carry_a_splitting_scope` in crates/coordinator/tests/it/fanout.rs (seen red before the change)

Not measured: the latency win at a wide index and the memory and thread cost of a wider fan-out; the default stays 8 until that is measured. Not run locally: gate.sh, coverage, mutation sweep.
- AC-5: `the_default_width_is_sixteen_and_eight_is_still_available` in crates/node/tests/it/fanout_setting.rs (seen red with the default at 8)
