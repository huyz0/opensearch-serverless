# Stock discovery calls: verified

Run on 2026-12-02 in a Linux sandbox, emulator numbers provisional: `cargo test -p oss-node --features reader,writer --test cluster_routes` and `cargo test -p oss-node --features reader,writer --lib info_route`.

- AC-1: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`, and `the_body_has_every_key_clients_read` for every key and its value.
- AC-2: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`.
- AC-3: `error_trace_is_taken_on_any_route_and_changes_nothing`.
- AC-4: `the_root_answers_the_stock_info_body_and_head_with_no_store_request`.
- AC-5: `a_missing_index_is_404_and_what_cannot_be_read_is_red_not_an_error` (health), `cat_indices_answers_names_lists_and_prefixes_and_refuses_paging` (cat), `what_is_not_an_index_is_refused_before_it_costs_more_than_a_read` (mapping), `what_cannot_be_frozen_is_refused_with_the_javas_status` (point in time), `a_failed_delete_is_a_conflict_or_not_found` (delete), and `a_missing_name_is_refused_or_skipped_and_nothing_resolving_is_refused` and `an_alias_naming_a_gone_index_is_refused_or_skips_that_index` (name resolution). Run: `cargo test -p oss-coordinator`, `cargo test -p oss-node --features reader,writer --test cluster_routes --test cat_routes --test pit_route`, `cargo test -p oss-node --features reader,writer,coordinator --test server`.
