# Verified: `lenient` on a `match` query

Recorded on 2026-12-04.

- AC-1: `a_lenient_match_matches_nothing_where_the_field_cannot_take_the_text` (`crates/reader/src/dsl/queries/full_text_fuzzy_tests.rs`)
- AC-2: `a_lenient_match_matches_nothing_where_the_field_cannot_take_the_text` (`full_text_fuzzy_tests.rs`)
- AC-3: `a_lenient_match_on_a_field_that_cannot_read_the_text_matches_nothing` (`crates/node/tests/it/search_match_fuzziness.rs`)

Each was seen red: the unit test against the refusal of `lenient` before the change, and the end-to-end test with the lenient branch planted off.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test it`, and `scripts/gate.sh --no-coverage`. Not run locally: coverage and mutation, which are left to CI.
