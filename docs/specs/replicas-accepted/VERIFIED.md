# Verified: a replica count above 0 is accepted and ignored

- AC-1: `a_replica_count_is_accepted_by_default_and_refused_when_the_switch_is_off` in crates/coordinator/tests/it/replicas_switch.rs and `a_count_is_a_whole_number_and_above_zero_follows_the_switch` in crates/coordinator/src/indices/replicas.rs
- AC-2: `a_replica_count_is_accepted_by_default_and_refused_when_the_switch_is_off` in crates/coordinator/tests/it/replicas_switch.rs
- AC-3: `a_create_accepts_a_replica_count_and_the_index_has_none` in crates/node/tests/server/settings_route/runner.rs and `the_runner_sets_any_replica_count_and_the_index_still_reads_zero` in crates/node/tests/server/settings_route/runner.rs
