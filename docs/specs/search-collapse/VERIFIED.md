# `_search` collapse: verified

Run 2026-11-26 (AC-8 and AC-9 on 2026-12-03) in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-node --all-features --test it -- collapse::` and `cargo test -p oss-reader --lib collapse`.

- AC-1: `a_keyword_keeps_the_best_hit_of_each_value` in crates/node/tests/it/collapse.rs
- AC-2: `from_and_size_page_the_groups` in crates/node/tests/it/collapse.rs
- AC-3: `a_sort_orders_the_groups_by_their_best_hit` in crates/node/tests/it/collapse.rs
- AC-4: `a_number_collapses_the_same_way` in crates/node/tests/it/collapse.rs
- AC-5: `what_stock_refuses_is_refused` in crates/node/tests/it/collapse.rs and `what_stock_refuses_is_refused_as_stock_does` in crates/search/src/dsl/collapse_tests.rs
- AC-6: `the_window_grows_by_four_to_the_cap_and_no_further` in crates/search/src/search_collapse_tests.rs
- AC-7: `a_collapse_adds_no_warm_store_request` in crates/node/tests/it/collapse.rs
- AC-8: `inner_hits_expand_each_group` and `what_stock_refuses_is_refused` in crates/node/tests/it/collapse.rs, `inner_hits_are_one_object_or_an_array_of_them` and `what_stock_refuses_is_refused_as_stock_does` in crates/search/src/dsl/collapse_tests.rs, `a_group_is_its_value_or_the_absence_of_one` in crates/search/src/search_collapse_inner_tests.rs, and `the_group_without_a_value_expands_to_its_own_documents_and_no_nested_one` in crates/node/tests/it/collapse_written.rs (an index written through the node: the group without a value, nested objects beside it, and a nested query's inner hits refused beside them; it passed on its first run, and fails when the group filter tests another field)
- AC-9: `inner_hits_add_no_warm_store_request` in crates/node/tests/it/collapse.rs

Not run: a search that exceeds the cap end to end (it needs over 100,000 matching documents) and answers against a recorded Java OpenSearch.
