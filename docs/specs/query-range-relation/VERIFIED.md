# Verified: `relation` on a `range` query

Recorded on 2026-12-04.

- AC-1: `a_range_may_carry_a_name_and_a_relation_and_refuses_a_second_bound` (`crates/search/src/dsl/parse_gaps_tests.rs`)
- AC-2: `a_range_on_a_string_field_matches_the_terms_in_its_bounds` (`crates/node/tests/it/string_range.rs`)

Each was seen red: the unit test against the refusal of `relation` before the change, and the end-to-end test with the relation check planted off.

Two independent reviews, both FIX FIRST on the same point: a `null`, object or array relation was read as text where `parser.text()` refuses it. Fixed by reading it with the `geo_shape` query's value-text helper, now shared in `dsl/values.rs`, with a case for each; the null case failed against the first version, which accepted it. Also taken: the relation is no longer listed as refused in `docs/compatibility.md`. Left: asserting the error type beside the message, which the shared range test helper does not return.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test string_range`, and `scripts/gate.sh --no-coverage`. Not run locally: coverage and mutation, which are left to CI.
