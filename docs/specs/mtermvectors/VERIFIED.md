# Verified: `_mtermvectors`

Run on 2026-12-03 in a Linux sandbox: `cargo test -p oss-node --all-features --test termvectors_api` (5 passed), the two new tests seen red first with no route ("no handler found"); `cargo test -p oss-node --all-features --lib security_authz` (8 passed), the new rule test seen red without its row.

- AC-1: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/termvectors_api.rs
- AC-2: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/termvectors_api.rs
- AC-3: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/termvectors_api.rs
- AC-4: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/termvectors_api.rs
- AC-5: `a_multi_term_vectors_on_open_shards_makes_no_store_request` in crates/node/tests/termvectors_api.rs
- AC-6: `a_multi_term_vectors_is_its_index_read_action` in crates/node/src/security_authz/tests.rs
