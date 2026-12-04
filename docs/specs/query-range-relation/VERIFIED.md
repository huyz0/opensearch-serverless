# Verified: `relation` on a `range` query

Recorded on 2026-12-04.

- AC-1: `a_range_may_carry_a_name_and_a_relation_and_refuses_a_second_bound` (`crates/reader/src/dsl/parse_gaps_tests.rs`)
- AC-2: `a_range_on_a_string_field_matches_the_terms_in_its_bounds` (`crates/node/tests/string_range.rs`)

Each was seen red: the unit test against the refusal of `relation` before the change, and the end-to-end test with the relation check planted off.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test string_range`, and `scripts/gate.sh --no-coverage`. Not run locally: coverage and mutation, which are left to CI.
