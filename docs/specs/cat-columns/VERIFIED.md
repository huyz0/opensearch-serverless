# Verified: the cat tables take `h` and `s`

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-coordinator --test it cat`, `cargo test -p oss-node --features reader,writer --test cat_routes --test nodes_routes`.

- AC-1: `h_picks_columns_by_name_alias_or_glob_and_drops_what_it_does_not_know` in crates/coordinator/tests/it/cat.rs
- AC-2: `s_sorts_by_names_or_aliases_numbers_as_numbers_and_refuses_an_unknown_key` in crates/coordinator/tests/it/cat.rs
- AC-3: `an_index_row_is_open_with_no_replicas` in crates/coordinator/tests/it/cat.rs
- AC-4: `the_cat_tables_take_h_and_s_and_a_list_walk_refuses_s` in crates/node/tests/it/cat_routes.rs and `cat_nodes_draws_stock_columns_and_refuses_when_the_membership_is_unreadable` in crates/node/tests/it/nodes_routes.rs
