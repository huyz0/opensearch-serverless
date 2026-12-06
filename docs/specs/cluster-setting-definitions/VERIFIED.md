# Verification

- AC-1: `describe::cluster_setting_definitions_use_declared_metadata_without_store_reads` covers exact, repeated and prefix selectors. `describe::cluster_description_reports_the_canonical_loaded_plugin_setting_keys` covers loaded manifest definitions, including three keys the stock route cannot describe as concrete definitions.
- AC-2: `describe::cluster_setting_definition_selectors_have_stock_validation` checks the 400 envelopes against OpenSearch 3.10.0. The two selection tests check declared metadata and empty results.
- AC-3: `security_authz::tests::the_discovery_routes_are_cluster_monitor_actions_and_multi_get_checks_its_body` asserts the monitor action. `describe::cluster_setting_definitions_use_declared_metadata_without_store_reads` checks filtering and zero object-store operations after a persistent update.
