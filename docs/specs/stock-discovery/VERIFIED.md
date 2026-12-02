# Stock discovery calls: verified

Run on 2026-12-02 in a Linux sandbox, emulator numbers provisional: `cargo test -p oss-node --features reader,writer --test cluster_routes --test nodes_routes` and `cargo test -p oss-node --features reader,writer --lib info_route`.

- AC-1: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`, and `the_body_has_every_key_clients_read` for every key and its value.
- AC-2: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`.
- AC-3: `error_trace_is_taken_on_any_route_and_changes_nothing`.
- AC-4: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`.
- AC-5: `a_missing_index_is_404_and_what_cannot_be_read_is_red_not_an_error` (health), `cat_indices_answers_names_lists_and_prefixes_and_refuses_paging` (cat), `what_is_not_an_index_is_refused_before_it_costs_more_than_a_read` (mapping), `what_cannot_be_frozen_is_refused_with_the_javas_status` (point in time), `a_failed_delete_is_a_conflict_or_not_found` (delete), and `a_missing_name_is_refused_or_skipped_and_nothing_resolving_is_refused` and `an_alias_naming_a_gone_index_is_refused_or_skips_that_index` (name resolution). Run: `cargo test -p oss-coordinator`, `cargo test -p oss-node --features reader,writer --test cluster_routes --test cat_routes --test pit_route`, `cargo test -p oss-node --features reader,writer,coordinator --test server`.
- AC-6: `nodes_info_answers_each_live_node_with_no_store_request`, and `addresses_and_roles_are_drawn_as_stock_draws_them` for the publish address.
- AC-7: `nodes_info_filters_by_node_and_metric_as_stock_reads_the_path`, and `one_segment_is_metrics_only_when_every_name_is_one`.
- AC-8: `cat_nodes_draws_stock_columns_and_refuses_when_the_membership_is_unreadable`.
- AC-9: `nodes_info_answers_each_live_node_with_no_store_request`, `nodes_info_filters_by_node_and_metric_as_stock_reads_the_path` and `cat_nodes_draws_stock_columns_and_refuses_when_the_membership_is_unreadable`, each asserting no store request. Run: `cargo test -p oss-node --features writer --test nodes_routes` and `cargo test -p oss-node --features writer --lib nodes_route`.
- AC-10: `wait_for_nodes_waits_and_a_wait_that_ran_out_is_408` (the unscoped status wait), `an_unscoped_health_answers_the_node_half_and_says_it_is_partial` (the counters), `cat_health_is_one_row_in_text_or_json` and `the_health_row_has_stock_columns_and_dashes_an_unasked_shard_count` (the columns). Run: `cargo test -p oss-node --features reader,writer --test cluster_routes --test cat_routes`, `cargo test -p oss-coordinator --test it cat`.
- AC-11: `the_discovery_routes_are_cluster_monitor_actions_and_a_multi_get_needs_all_access` (`cargo test -p oss-node --features reader,writer,coordinator --lib security_authz`).
- AC-12: `the_nodes_apis_not_served_are_refused_not_read_as_a_node_name` in crates/node/tests/nodes_routes.rs (200 with an empty node list before)
- AC-13: `cat_nodes_draws_stock_columns_and_refuses_when_the_membership_is_unreadable` in crates/node/tests/nodes_routes.rs (the rows, no store request) and `the_discovery_routes_are_cluster_monitor_actions_and_a_multi_get_needs_all_access` (the rule). Run: `cargo test -p oss-node --all-features --test nodes_routes`, `cargo test -p oss-node --all-features --lib security_authz`. Seen red (404) before the route.
