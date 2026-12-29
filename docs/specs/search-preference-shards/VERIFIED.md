# Verified: `preference=_shards:<ids>`

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test search_preference` (3 passed), seen red with the narrowing ignored (the first two tests) and with the point-in-time and asynchronous-search refusals removed (the third); `cargo test -p oss-node --all-features --lib uri_query::route` (2 passed).

- AC-1: `each_shard_alone_reads_every_document_once` in crates/node/tests/it/search_preference.rs
- AC-2: `each_shard_alone_reads_every_document_once` in crates/node/tests/it/search_preference.rs
- AC-3: `a_one_shard_index_and_an_msearch_item_are_narrowed_too` in crates/node/tests/it/search_preference.rs
- AC-4: `a_one_shard_index_and_an_msearch_item_are_narrowed_too` in crates/node/tests/it/search_preference.rs
- AC-5: `a_one_shard_index_and_an_msearch_item_are_narrowed_too` in crates/node/tests/it/search_preference.rs
- AC-6: `preference_combines_with_routing_and_spans_several_indexes` in crates/node/tests/it/search_preference.rs
- AC-7: `preference_combines_with_routing_and_spans_several_indexes` in crates/node/tests/it/search_preference.rs
