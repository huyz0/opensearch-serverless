# Request tracing and structured logging: verification

Slices 1 to 3 (context, `traceparent`, JSON log lines, the REST edge, transport headers, spans, the ring and `GET /_trace/{id}`, the exporter and the settings) run in the cloud sandbox with `cargo test -p oss-obs -p oss-rest -p oss-transport` and `cargo test -p oss-node --all-features --lib usage_metrics settings` and `--test trace_route --test metrics_route`. The tests of this slice were written together with the code, not seen failing first.

- AC-1: `a_traceparent_round_trips` and `a_malformed_traceparent_is_ignored` (oss-obs, `src/trace.rs`), and `a_missing_or_bad_traceparent_mints_a_fresh_trace` (`src/context.rs`).
- AC-2: `an_incoming_traceparent_is_adopted_and_returned` and `a_request_without_one_gets_a_fresh_trace_each_time` (rest, `tests/trace_context.rs`); the opaque id echo is `pipelined_requests_are_answered_in_order_and_ids_are_echoed` (`tests/server.rs`).
- AC-3: `a_scope_sets_nests_and_restores` and `a_scope_restores_when_the_thread_unwinds` (oss-obs, `src/context.rs`); `a_connection_does_not_leak_one_request_context_into_the_next` (rest, `tests/trace_context.rs`).
- AC-4: `the_context_and_fields_are_added`, `values_are_escaped_so_a_line_stays_one_object` and `a_line_has_the_base_fields_and_no_context_without_one` (oss-obs, `src/log.rs`).
- AC-5: `a_disabled_level_does_not_evaluate_its_fields` (oss-obs, `src/log.rs`); the request path stays allocation-free: `a_keep_alive_request_does_not_allocate` (rest, `tests/request_alloc.rs`).
- AC-6: `a_call_made_in_a_request_reaches_the_handler_with_its_trace_opaque_id_and_tenant` and `a_mac_signed_inside_a_request_verifies_over_the_headers_the_call_carries` (transport, `tests/wire/trace_context.rs`); the first fails when the client stops adding the headers.
- AC-7: `a_call_outside_a_request_gets_a_fresh_trace_at_the_handler` and `a_frame_without_the_headers_gets_a_fresh_trace` (transport, `tests/wire/trace_context.rs`; oss-obs, `src/context.rs`).
- AC-8: `a_sampled_call_is_recorded_on_both_nodes_under_one_trace` (transport, `tests/wire/trace_context.rs`) and `a_sampled_request_records_a_root_and_its_children` (oss-obs, `src/span.rs`). The writer freshness check, tail fetch and shard call all go through `Client::call`.
- AC-9: `an_unsampled_request_records_nothing_unless_it_was_slow` (oss-obs, `src/span.rs`).
- AC-10: `the_route_returns_the_spans_held_for_a_trace_and_refuses_the_rest` (node, `tests/trace_route.rs`) and `the_ring_is_bounded_and_evicts_the_oldest` (oss-obs, `src/span.rs`).
- AC-11: `nothing_is_allocated_or_recorded_while_tracing_is_off` and `nothing_is_queued_without_an_endpoint` (oss-obs, `src/span.rs`, `src/export.rs`), `the_endpoint_starts_and_stops_the_exporter_and_an_unusable_one_changes_nothing` (node, `src/tracing_setting.rs`: no endpoint, no thread), and `a_keep_alive_request_does_not_allocate` (rest, `tests/request_alloc.rs`) with tracing off.
- AC-12: `spans_reach_the_collector_as_otlp_json`, `a_full_queue_drops_and_counts_without_blocking` and `a_collector_that_refuses_or_is_gone_counts_failed_spans_and_the_thread_goes_on` (oss-obs, `src/export.rs`); `a_batch_is_an_otlp_json_request` (`src/otlp.rs`); `the_counters_are_prometheus_text` (node, `src/tracing_setting.rs`).
- AC-13: `the_register_drives_the_switches_and_a_bad_value_keeps_the_one_in_force` and `the_nodes_settings_form_a_valid_registry` (node, `src/tracing_setting.rs`, `src/settings.rs`); no `OSS_*` variable is read by `oss-obs` (it reads no environment).
- AC-14: `a_request_without_a_traceparent_is_sampled_by_the_rate` and `head_sampling_follows_the_rate_and_only_while_enabled` (oss-obs, `src/span.rs`).
- AC-15: NOT-RUN: slice 4.
