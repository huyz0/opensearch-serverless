# Reader: the `geo_distance` aggregation: verified

Run on 2026-11-30 (Linux cloud container).

- AC-1: `an_assembled_node_answers_the_geo_metric_aggregations_as_stock_opensearch_did` (crates/compat/tests/node_cluster/geo.rs) replays the 29 `geo_distance agg` steps of the stock recording; the parse and refusals are also held by `the_origin_comes_in_every_point_form_and_under_its_aliases`, `refusals_read_as_opensearch_words_them` and `no_ranges_parse_and_fail_the_shard_instead` (aggs/bucket/geo_distance_tests.rs)
- AC-2: `an_assembled_node_answers_the_geo_metric_aggregations_as_stock_opensearch_did`, `a_geo_metric_runs_under_a_geo_distance_and_a_terms`
- AC-3: `an_open_lower_end_is_written_as_zero_and_keyed_as_a_star` writes the body; the typed name is held by `every_value_has_the_type_its_java_class_writes` (aggs/metric/typed.rs)
- AC-4: the result reduces as a range result does: `counts_add_per_range_across_shards` (aggs/bucket/range_tests.rs)
- AC-5: `the_builder_ends_with_the_origin_ranges_keyed_distance_type_and_unit`, `a_geo_distance_builder_reads_back`, `an_unknown_unit_or_distance_type_is_refused`, `the_answer_is_named_geo_distance_and_laid_out_as_a_range` (crates/transport/tests/it/search_shard_geo_distance.rs), `a_geo_distance_becomes_the_body_the_reader_parses` (node convert_tests.rs), `a_geo_distance_is_answered_under_its_own_name_with_generated_keys` (node tests/ranges.rs). ⚠️ The expected bytes are written from `GeoDistanceAggregationBuilder.java` and `InternalRange.java` at 3.10.0, not recorded from the Java classes: Maven Central refused the 3.10.0 jars (HTTP 429) in this sandbox. Record them with a `GeoDistanceRecordings.java` beside `RangeRecordings.java` when the jars can be fetched.
