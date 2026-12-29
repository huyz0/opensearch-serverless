# Verified: `_mtermvectors`

Run on 2026-12-03 in a Linux sandbox: `cargo test -p oss-node --all-features --test termvectors_api` (5 passed), the two new tests seen red first with no route ("no handler found"); `cargo test -p oss-node --all-features --lib security_authz` (8 passed), the new rule test seen red without its row. After the code review: the id-and-doc refusal and the null `_id` seen red then green in `termvectors_api` (5 passed); the security cases seen red (no reason naming the path index) then green, `cargo test -p oss-node --all-features --test server -- a_dls_role_sees_only_matching_documents_through_search_and_count a_request_that_could_return_values_another_way_is_refused` (2 passed).

- AC-1: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/it/termvectors_api.rs
- AC-2: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/it/termvectors_api.rs
- AC-3: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/it/termvectors_api.rs
- AC-4: `a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it` in crates/node/tests/it/termvectors_api.rs
- AC-5: `a_multi_term_vectors_on_open_shards_makes_no_store_request` in crates/node/tests/it/termvectors_api.rs
- AC-6: `a_multi_term_vectors_is_its_index_read_action` in crates/node/src/security_authz/tests.rs
- AC-7: `a_dls_role_sees_only_matching_documents_through_search_and_count` in crates/node/tests/server/boot_security_dls.rs; `a_request_that_could_return_values_another_way_is_refused` in crates/node/tests/server/boot_security_fls.rs

The security subset is tightened by [action scopes](../security-action-scopes/SPEC.md); the earlier dated runs above do not establish the new refusal criteria. See that slice's VERIFIED.md for its final test evidence.
