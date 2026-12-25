# Verified: stock shard wire aggregation results

- AC-1: `every_recording_decodes_and_re_encodes_to_the_same_bytes`, `every_ported_writeable_is_recorded`, `decoded_fields_are_the_recorded_ones`, `top_hits_carry_the_recorded_docs_and_hits` (crates/stock-wire/tests/aggs.rs); recordings by `fixtures/stock-wire/AggsWireRecordings.java`, run against the 3.10.0 jars on 2026-12-24.
- AC-2: `typed_metrics_and_metadata_encode_to_the_recorded_bytes`, `typed_terms_encode_to_the_recorded_bytes`, `typed_buckets_encode_to_the_recorded_bytes`.
- AC-3: `a_writeable_not_ported_is_refused_by_name`, `an_unknown_terms_order_is_refused`, `roundings_refuse_what_java_never_writes`, `composite_refuses_an_unknown_missing_order_and_unmatched_formats`, `metadata_must_be_a_map`, `a_cardinality_sketch_is_bounded_by_its_precision`, `an_unknown_id_and_deep_nesting_are_refused`.
- AC-4: `no_prefix_or_byte_flip_panics`, `nested_results_hold_memory_in_proportion_to_the_input`, `results_nest_to_the_bound_and_no_deeper`, `hits_under_results_share_the_results_nesting_budget` (256 KiB stack under `--release`; 1 MiB unoptimised, where the deepest decode measured between 512 and 768 KiB), `a_cardinality_sketch_is_bounded_by_its_precision`.
- AC-5: `empty_bucket_info_must_match_min_doc_count`, `roundings_refuse_what_java_never_writes`, `results_nest_to_the_bound_and_no_deeper`, `a_cardinality_sketch_is_bounded_by_its_precision`, `composite_refuses_an_unknown_missing_order_and_unmatched_formats`, `metadata_must_be_a_map`.
- AC-6: `scripts/tree-checks.sh`
- AC-7: `fields_of_one_type_are_in_java_order`.
