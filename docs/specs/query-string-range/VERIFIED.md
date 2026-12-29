# Verified: range queries on text and keyword fields

Recorded on 2026-12-03.

- AC-1: `a_range_on_a_string_field_is_a_range_of_its_terms` (`crates/search/src/lucene_query_tests.rs`) and `a_range_on_a_string_field_matches_the_terms_in_its_bounds` (`crates/node/tests/it/string_range.rs`)
- AC-2: `a_range_on_a_string_field_is_a_range_of_its_terms` and `a_range_on_a_string_field_matches_the_terms_in_its_bounds`
- AC-3: `a_range_of_strings_normalizes_its_bounds_by_the_field` (`crates/search/src/dsl/queries/query_string_range_tests.rs`) and `a_range_on_a_string_field_matches_the_terms_in_its_bounds`
- AC-4: `span_multi_builds_lucene_s_wrapper`, `span_multi_refuses_what_this_node_cannot_build` and `span_multi_finds_the_documents_its_terms_match_in_place` (`crates/search/src/dsl/queries/span_multi_tests.rs`), and `a_range_on_a_string_field_matches_the_terms_in_its_bounds`

Each was seen red:
- The three unit tests failed against the refusal before the change.
- The end-to-end test failed with the string arm of `lucene_range::range_in` planted back to a refusal.
- AC-3's `analyzer: standard` cases, in the unit and end-to-end tests, failed with the named analyzer ignored.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test string_range`, and `scripts/gate.sh --no-coverage`. Not run locally: coverage and mutation, which are left to CI. Two independent reviews: one MERGE, one FIX FIRST for a keyword's bounds under `analyzer: standard`, which Java lowercases; fixed, with its minor points (comments, the stale refusal message, the spec's list of differences). Not compared with a stock OpenSearch 3.10.0 answer: the expectations follow `StringFieldType.rangeQuery`, `QueryStringQueryParser.getRangeQuerySingle` and `SpanMultiTermQueryBuilder.doToQuery` as read.
