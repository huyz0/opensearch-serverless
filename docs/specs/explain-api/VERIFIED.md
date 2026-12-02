# Verified: `_explain`

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test explain_api` (2 passed), seen red with the route renamed; AC-6 and AC-7 seen red on the first version (shard 0 of a multi-shard index refused, a hidden document explained).

- AC-1: `explain_answers_a_documents_explanation_on_its_shard` in crates/node/tests/explain_api.rs
- AC-2: `explain_answers_a_documents_explanation_on_its_shard` in crates/node/tests/explain_api.rs
- AC-3: `explain_answers_a_documents_explanation_on_its_shard` in crates/node/tests/explain_api.rs
- AC-4: `explain_answers_a_documents_explanation_on_its_shard` in crates/node/tests/explain_api.rs
- AC-5: `explain_answers_a_documents_explanation_on_its_shard` in crates/node/tests/explain_api.rs
- AC-6: `explain_routes_each_document_to_its_own_shard_from_cold` in crates/node/tests/explain_api.rs
- AC-7: `a_dls_role_sees_only_matching_documents_through_search_and_count` in crates/node/tests/server/boot_security_dls.rs
