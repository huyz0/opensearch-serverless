# Verification

- AC-1: `stats_selectors_filter_the_local_response_without_storage` replayed comma-separated selection and path precedence.
- AC-2: `stats_selectors_filter_the_local_response_without_storage` verified omission of unselected cluster fields, mixed selectors, and sorted invalid-name errors.
- AC-3: `stats_selectors_filter_the_local_response_without_storage` replayed a list containing an unknown and a local node, and an empty successful response for an unknown node alone.
- AC-4: `stats_selectors_filter_the_local_response_without_storage` measured zero object-store requests for all selectors.
- AC-5: `stats_replay_stock_query_modes_and_filter_counters` ran the pinned stock query-mode cases over HTTP. `query_modes_and_filter_counts_do_not_cross_buckets` passed in a standalone compile of the counter module.

All eight tests in `cargo test --locked -p oss-node --features reader,writer,coordinator --test server knn_api:: -- --test-threads=1` passed.

The [stock response recording](../../../fixtures/stock-plugins/stats-selection-recording.json) contains eight cases from OpenSearch 3.10.0 with k-NN 3.10.0.0. Only the local node name in the selected request and node IDs in the responses were normalized.

The [stock query counter recording](../../../fixtures/stock-plugins/stats-query-modes-recording.json) records the query modes, filter presence, and observed counter deltas for a single node.
