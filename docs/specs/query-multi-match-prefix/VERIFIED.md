# Verified: `multi_match` of types `phrase_prefix` and `bool_prefix`

Run 2026-12-03 in a Linux cloud sandbox (emulator store): `cargo test -p oss-reader --all-features --lib -- full_text_tests` and `cargo test -p oss-node --all-features --test it -- multi_match_prefix`. Both new reader tests and the node test failed before the change (the types were refused).

- AC-1: `multi_match_prefix_types_combine_each_field_s_single_field_query` in crates/reader/src/dsl/queries/full_text_tests.rs
- AC-2: `multi_match_prefix_types_refuse_what_opensearch_refuses` in crates/reader/src/dsl/queries/full_text_tests.rs
- AC-4: `multi_match_prefix_types_combine_each_field_s_single_field_query` in crates/reader/src/dsl/queries/full_text_tests.rs and `each_prefix_type_answers_as_its_single_field_query` in crates/node/tests/it/multi_match_prefix.rs
- AC-3: `each_prefix_type_answers_as_its_single_field_query` in crates/node/tests/it/multi_match_prefix.rs

Not run: answers against a recorded Java OpenSearch; the expected queries are derived from the Java named in the spec.
