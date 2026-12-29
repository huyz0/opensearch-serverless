# Verified: cat null cells

- AC-1: `a_missing_cell_is_null` in crates/coordinator/tests/it/cat.rs.
- AC-2: `s_sorts_by_names_or_aliases_numbers_as_numbers_and_refuses_an_unknown_key` in crates/coordinator/tests/it/cat.rs.
- AC-3: `the_doc_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard` in crates/node/tests/it/cat_docs.rs and `store_reads_each_shard_commit_only_when_drawn` in crates/node/tests/it/cat_shards.rs.
