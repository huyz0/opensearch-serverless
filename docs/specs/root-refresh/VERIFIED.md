# Verification

- AC-1: `both_root_refresh_methods_use_the_same_shard_publication` checks both HTTP methods, shard counts and visibility after explicit refresh. `root_refresh_distinguishes_an_unavailable_owner_from_a_failed_refresh` checks grouped errors and HTTP status.
- AC-2: `root_refresh_resolves_aliases_and_data_streams_by_key` checks derived keys and deduplication. `both_root_refresh_methods_use_the_same_shard_publication` checks the wildcard and literal combination.
- AC-3: `root_refresh_checks_options_and_bounded_catalog_before_shard_calls` compares validated options and missing names with stock OpenSearch 3.10.0. `disabling_wildcard_expansion_preserves_stock_multiterm_missing_errors` checks the multi-selector envelope before dispatch.
- AC-4: `root_refresh_checks_options_and_bounded_catalog_before_shard_calls` verifies that catalog overflow stops before GETs and that oversized shard plans stop before dispatch.
- AC-5: `the_maintenance_calls_need_their_index_action_and_the_index_less_forms_all_access` checks the permission boundary. `the_refresh_forwarder_distinguishes_transport_availability_from_operation_failure` verifies production classification of a refusal, a retiring owner and a genuine remote failure.
