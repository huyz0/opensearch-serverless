# Prometheus metrics: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator`. The tests failed to compile before the route existed, then passed.

- AC-1: `the_body_is_prometheus_text_with_the_ledger_s_totals` (node, `tests/metrics_route.rs`; its helper checks the HELP, TYPE and sample grammar of every line).
- AC-2: `the_body_is_prometheus_text_with_the_ledger_s_totals` (node, `tests/metrics_route.rs`): requests by op, bytes and cost units against a known PUT.
- AC-3: `a_held_reservation_raises_its_pool_s_in_use_only` (node, `tests/metrics_route.rs`).
- AC-4: `a_gate_that_is_on_is_reported_as_gauges_and_counters` and `the_search_gate_and_queue_families_appear_only_when_they_are_on` and `a_queue_that_is_on_reports_what_it_has_done` (node, `tests/metrics_route.rs`).
- AC-5: `a_node_without_store_usage_serves_no_usage_route` and `a_node_with_no_store_usage_setting_serves_the_usage_route` (node, `tests/server/boot_usage.rs`). `a_user_without_the_administrator_role_is_refused_the_usage_and_metrics_routes` (node, `tests/server/boot_usage.rs`): a booted node with security on refuses both routes to a user with no role (403) and to an anonymous caller (401), and serves them to the administrator.
- AC-6: `a_scrape_makes_no_blob_request` (node, `tests/metrics_route.rs`).
- AC-7: `the_process_and_host_gauges_come_from_this_node` (node, `tests/metrics_route.rs`) and `a_reading_becomes_one_sample_a_family_with_finite_numbers` (node, `src/process_metrics.rs`).
- AC-8: `a_cold_then_a_warm_search_are_told_apart` (node, `tests/search_time_split.rs`) and `a_request_is_counted_by_the_furthest_source_it_reached` (node, `src/request_breakdown.rs`).
- AC-9: `a_cold_then_a_warm_search_are_told_apart` (node, `tests/search_time_split.rs`), `the_phases_add_up_to_what_the_request_took` (node, `src/request_breakdown.rs`) and `a_request_reports_where_its_time_went` (blob, `src/cost.rs`).
- AC-10: `a_request_reports_where_its_time_went` (blob, `src/cost.rs`) and `a_get_that_never_fanned_out_has_no_phases_but_has_its_parts` (node, `src/request_breakdown.rs`).
