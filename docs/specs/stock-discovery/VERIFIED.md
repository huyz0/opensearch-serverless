# Stock discovery calls: verified

Run on 2026-12-02 in a Linux sandbox, emulator numbers provisional: `cargo test -p oss-node --features reader,writer --test cluster_routes` and `cargo test -p oss-node --features reader,writer --lib info_route`.

- AC-1: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`, and `the_body_has_every_key_clients_read` for every key and its value.
- AC-2: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`.
- AC-3: `error_trace_is_taken_on_any_route_and_changes_nothing`.
- AC-4: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`.
