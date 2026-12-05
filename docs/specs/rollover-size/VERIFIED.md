# Verified: rollover size conditions

- AC-1: `the_size_conditions_compare_the_sum_and_the_largest_shard` in crates/coordinator/tests/it/rollover.rs; `a_size_condition_compares_the_committed_bytes_and_costs_a_read_a_shard` in crates/node/tests/server/rollover_size.rs; the parser in `a_size_reads_with_a_unit_and_prints_in_the_largest_one` in crates/coordinator/src/indices/byte_value.rs
- AC-2: `the_size_conditions_compare_the_sum_and_the_largest_shard` in crates/coordinator/tests/it/rollover.rs
- AC-3: `a_size_condition_compares_the_committed_bytes_and_costs_a_read_a_shard` in crates/node/tests/server/rollover_size.rs (the budget row `rollover.size.requests`)
- AC-4: `a_shard_with_no_commit_refuses_instead_of_counting_short` in crates/node/tests/server/rollover_size.rs
- AC-5: `the_body_names_only_supported_object_fields_and_conditions` in crates/coordinator/tests/it/rollover.rs
