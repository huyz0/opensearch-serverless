# `function_score` script_score in Painless: verified

Run 2026-11-27 in a Linux cloud sandbox (emulator store, so numbers are provisional).

- AC-1: `painless_is_served_only_while_the_switch_is_on` (crates/reader/src/dsl/queries/script_switch_tests.rs), `painless_source_is_compiled_by_default_and_refused_when_its_variable_says_so` (crates/node/src/boot/config/tests/switches.rs), and `what_is_not_served_is_refused` in crates/node/tests/it/function_score_script.rs with the switch off.
- AC-2: `painless_scores_like_the_same_expression` in crates/node/tests/script_score_painless.rs
- AC-3: `a_script_reads_the_score_and_declares_variables` in crates/node/tests/script_score_painless.rs
- AC-4: `what_painless_rejects_or_this_node_cannot_run_is_refused` in crates/node/tests/script_score_painless.rs and `a_scripts_exception_is_a_script_exception_with_its_cause` in crates/reader/src/script_failure.rs
- AC-5: `a_painless_script_adds_no_store_request` in crates/node/tests/script_score_painless.rs
- AC-6: `a_painless_script_field_is_written_for_each_hit` in crates/node/tests/script_score_painless.rs
- AC-7: `a_painless_script_sorts_hits` in crates/node/tests/script_score_painless.rs
- AC-8: `a_script_query_matches_where_the_script_is_true` in crates/node/tests/script_score_painless.rs

Not run: scores against a recorded Java OpenSearch; a keyword field read by a script (the engine's kind is covered in lucene-rust, not over this node's mapping).
- AC-9: `a_metric_aggregation_reads_a_painless_script` in crates/node/tests/script_score_painless.rs
- AC-10: `a_metric_script_runs_under_every_kind_of_bucket` in crates/node/tests/script_score_painless.rs, failed with the fix removed (each bucket's scripted maximum was null), run 2026-12-03 (Linux cloud container)
- AC-11: `a_terms_over_a_number_script_buckets_its_values_as_doubles` in crates/node/tests/script_terms_painless.rs, refused on main (the [terms] aggregation's [script] is not supported), run 2026-12-03 (Linux cloud container)
- AC-12: `a_terms_over_a_script_without_a_number_type_buckets_its_values_as_strings` and `a_terms_over_a_string_script_adds_no_store_request` in crates/node/tests/script_terms_painless.rs, refused with a 400 on main (the tie at the shard's cut failed with the numeric cut left in place), and the reader's `a_shard_keeps_its_best_keys_by_the_order_and_sends_them_by_key`, `such_a_terms_under_every_kind_of_bucket_is_converted` (crates/reader/src/aggs/bucket/script_keys_convert_tests.rs) and `a_key_keeps_its_id_and_the_keys_stop_at_their_bound`, `the_keys_reach_their_byte_and_count_bounds_exactly` and `each_search_gets_fresh_keys_and_a_request_without_them_is_borrowed` (crates/reader/src/aggs/bucket/script_keys_tests.rs), run 2026-12-03 (Linux cloud container)
