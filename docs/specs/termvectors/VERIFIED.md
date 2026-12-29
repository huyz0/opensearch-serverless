# Verified: `_termvectors`

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test termvectors_api` (3 passed), seen red with the indexer's offsets turned off (AC-1 failed) and before keyword offsets were recorded (AC-2 failed); `cargo test -p oss-node --all-features --test server boot_security_` (35 passed), seen red with the document-level filter and the field-level refusal removed.

- AC-1: `a_documents_vectors_are_its_analyzed_source_with_the_shards_statistics` in crates/node/tests/it/termvectors_api.rs
- AC-2: `a_documents_vectors_are_its_analyzed_source_with_the_shards_statistics` in crates/node/tests/it/termvectors_api.rs
- AC-3: `a_documents_vectors_are_its_analyzed_source_with_the_shards_statistics` in crates/node/tests/it/termvectors_api.rs
- AC-4: `an_artificial_document_is_analyzed_and_what_is_not_served_is_refused` in crates/node/tests/it/termvectors_api.rs
- AC-5: `an_artificial_document_is_analyzed_and_what_is_not_served_is_refused` in crates/node/tests/it/termvectors_api.rs
- AC-6: `a_call_on_an_open_shard_makes_no_store_request` in crates/node/tests/it/termvectors_api.rs
- AC-7: `a_dls_role_sees_only_matching_documents_through_search_and_count` in crates/node/tests/server/boot_security_dls.rs
- AC-7: `a_request_that_could_return_values_another_way_is_refused` in crates/node/tests/server/boot_security_fls.rs

The security subset is tightened by [action scopes](../security-action-scopes/SPEC.md); the earlier dated runs above do not establish the new refusal criteria. See that slice's VERIFIED.md for its final test evidence.
