# Request tracing and structured logging: verification

Slice 1 (context, `traceparent`, JSON log lines, the REST edge) run in the cloud sandbox with `cargo test -p oss-obs -p oss-rest`. The tests of this slice were written together with the code, not seen failing first.

- AC-1: `a_traceparent_round_trips` and `a_malformed_traceparent_is_ignored` (oss-obs, `src/trace.rs`), and `a_missing_or_bad_traceparent_mints_a_fresh_trace` (`src/context.rs`).
- AC-2: `an_incoming_traceparent_is_adopted_and_returned` and `a_request_without_one_gets_a_fresh_trace_each_time` (rest, `tests/trace_context.rs`); the opaque id echo is `pipelined_requests_are_answered_in_order_and_ids_are_echoed` (`tests/server.rs`).
- AC-3: `a_scope_sets_nests_and_restores` and `a_scope_restores_when_the_thread_unwinds` (oss-obs, `src/context.rs`); `a_connection_does_not_leak_one_request_context_into_the_next` (rest, `tests/trace_context.rs`).
- AC-4: `the_context_and_fields_are_added`, `values_are_escaped_so_a_line_stays_one_object` and `a_line_has_the_base_fields_and_no_context_without_one` (oss-obs, `src/log.rs`).
- AC-5: `a_disabled_level_does_not_evaluate_its_fields` (oss-obs, `src/log.rs`); the request path stays allocation-free: `a_keep_alive_request_does_not_allocate` (rest, `tests/request_alloc.rs`).
- AC-6: NOT-RUN: slice 2.
- AC-7: NOT-RUN: slice 2.
- AC-8: NOT-RUN: slice 2.
- AC-9: NOT-RUN: slice 2.
- AC-10: NOT-RUN: slice 2.
- AC-11: NOT-RUN: slice 3.
- AC-12: NOT-RUN: slice 3.
- AC-13: NOT-RUN: slice 3.
- AC-14: NOT-RUN: slice 3.
- AC-15: NOT-RUN: slice 4.
