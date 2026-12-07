# Verification

- AC-1: `root_named_and_wildcard_inventory_follow_stock_selection` checks root, empty and path precedence against live OpenSearch 3.10.0 probes.
- AC-2: `root_named_and_wildcard_inventory_follow_stock_selection` checks duplicates and literal keys. `inventory_reports_validation_and_missing_literals_as_stock_does` checks stock errors.
- AC-3: `root_named_and_wildcard_inventory_follow_stock_selection` checks glob ordering and exclusions. `inventory_reports_validation_and_missing_literals_as_stock_does` checks invalid names.
- AC-4: `root_named_and_wildcard_inventory_follow_stock_selection` checks template names, backing metadata and JSON filtering. `a_missing_stream_is_404_and_a_lost_backing_index_is_red` checks lost backing metadata.
- AC-5: `the_inventory_uses_one_raw_list_and_one_warm_template_marker` checks exact calls, truncation and the precedence of invalid positive and exclusion selectors without a LIST. `invalid_inventory_reads_distinct_literal_prefix_keys_in_one_round` checks duplicate names and the depth of preceding literal lookups. `independent_inventory_reads_share_a_round` checks metered parallel reads. `named_inventory_admits_large_backing_bookkeeping_before_backing_requests` checks a 100,000-entry stream under concurrent memory pressure. `the_minimum_node_budget_serves_a_named_stream_with_a_large_unrelated_template` checks the minimum supported pool.
- AC-6: `the_requests_are_the_budget_rows` checks CRUD costs. `a_stream_the_java_wrote_reads_and_deletes_with_every_backing_index` checks compatible stored metadata.
