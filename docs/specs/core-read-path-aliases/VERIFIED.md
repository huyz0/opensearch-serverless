# Verification

- AC-1: `index_route::get_index::named_settings_read_path_alias_selects_the_same_settings` compared status and bytes for the two route spellings with a wildcard setting selection and flat settings. A live stock OpenSearch 3.10.0 probe returned identical JSON for those requests.
- AC-2: `node_info_read_path_alias_selects_the_same_nodes_and_metrics` covered local and named nodes. A live stock OpenSearch 3.10.0 probe returned the same body for each spelling.
- AC-3: The settings wire test measured one descriptor GET and no other object-store calls. The nodes wire tests assert zero calls on alternate and canonical reads. `an_info_only_user_gets_info_and_has_no_stats_permission` exercised authentication and the route action table over the assembled node.
- AC-4: `the_explicit_info_path_keeps_node_selectors_and_metrics_separate` checked the reserved token in both positions. `an_info_only_user_gets_info_and_has_no_stats_permission` received 403 on three dedicated stats paths. All 15 `crates/node/tests/it/nodes_routes.rs` tests passed on Linux, including both existing node-stats tests.
