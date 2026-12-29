# Verified: scroll over a point in time

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test it scroll` (8 passed), `cargo test -p oss-node --all-features --lib scroll_id` (3 passed), `cargo test -p oss-node --all-features --test pit_route` (10 passed), `cargo test -p oss-reader --lib point_in_time` (1 passed). Each `it` test was seen red against a planted fault: the deadline moved on every page (AC-4), the cursor dropped (AC-1), the caller not scoped against the view's index (AC-8).

- AC-1: `a_scroll_returns_every_match_of_every_shard_once_then_an_empty_page`, `a_whole_shard_page_matches_a_live_search_and_next_pages_take_every_spelling` in crates/node/tests/it/scroll.rs
- AC-2: `a_cleared_or_expired_scroll_is_missing` in crates/node/tests/it/scroll.rs
- AC-3: `what_a_scroll_cannot_read_page_after_page_is_refused_and_freezes_nothing`, `a_node_without_scroll_views_refuses_a_scroll` in crates/node/tests/it/scroll.rs
- AC-4: `a_page_moves_the_deadline_only_once_half_the_keep_alive_is_gone`, `a_next_page_reads_the_view_record_and_nothing_else` in crates/node/tests/it/scroll.rs
- AC-5: `a_state_round_trips_through_its_id`, `base64_matches_the_rfc_vectors`, `text_that_is_no_id_is_refused` in crates/node/src/search_scroll_id.rs
- AC-6: `a_point_in_time_search_names_its_view_first` in crates/search/src/response_hits_tests.rs
- AC-7: `the_service_freezes_an_index_and_releases_its_view_for_a_scroll` in crates/node/tests/it/pit_route.rs
- AC-8: `every_page_is_scoped_against_the_view_index_by_document_level_security`, `a_whole_shard_page_matches_a_live_search_and_next_pages_take_every_spelling` in crates/node/tests/it/scroll.rs
