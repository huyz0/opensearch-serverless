# Reader: an aggregation's `meta`: verified

Run on 2026-11-30 (Linux cloud container).

- AC-1: `a_meta_is_written_first_in_the_body`, `values_are_written_as_java_reads_and_prints_them`, `keys_are_listed_in_hash_map_order_and_a_repeated_key_keeps_its_last_value` (aggs/metric/meta_tests.rs)
- AC-2: `an_aggregation_without_meta_writes_what_it_always_wrote`
- AC-3: the single-node writer and the coordinator's both write it; held by the stock replay of AC-5 through an assembled node, `an_assembled_node_answers_the_geo_metric_aggregations_as_stock_opensearch_did` (crates/compat/tests/node_cluster/geo.rs)
- AC-4: `an_empty_meta_is_an_empty_object`, `a_meta_on_a_parent_pipeline_is_refused`, `a_name_whose_meta_differs_between_aggregations_is_refused`, `a_meta_that_is_not_an_object_fails_to_parse`
- AC-5: `an_assembled_node_answers_the_geo_metric_aggregations_as_stock_opensearch_did` (the `geo_bounds with meta` and `geo_centroid with meta` steps)
- AC-6: `a_meta_on_a_sub_aggregation_is_kept_and_written_in_each_bucket`, `a_meta_on_a_sibling_pipeline_is_kept`
