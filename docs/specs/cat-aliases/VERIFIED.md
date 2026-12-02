# Verified: `_cat/aliases/{name}` draws a named alias

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --features reader,writer,coordinator --test server alias_route` (9 passed).

- AC-1: `cat_aliases_draws_a_named_alias_a_row_a_member_and_refuses_listing_every_alias` in crates/node/tests/server/alias_route.rs
