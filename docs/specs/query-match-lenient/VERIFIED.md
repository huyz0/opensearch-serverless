# Verified: `lenient` on a `match` query

Recorded on 2026-12-04.

- AC-1: `a_lenient_match_matches_nothing_where_the_field_cannot_take_the_text` (`crates/reader/src/dsl/queries/full_text_fuzzy_tests.rs`)
- AC-2: `a_lenient_match_matches_nothing_where_the_field_cannot_take_the_text` (`full_text_fuzzy_tests.rs`)
- AC-3: `a_lenient_match_on_a_field_that_cannot_read_the_text_matches_nothing` (`crates/node/tests/it/search_match_fuzziness.rs`)
- AC-4: `a_lenient_match_keeps_the_refusals_it_does_not_cover` (`full_text_fuzzy_tests.rs`)

Each was seen red: the first unit test against the refusal of `lenient` before the change, the second with the parse checks planted off, and the end-to-end test with the lenient branch planted off.

Two independent reviews, both FIX FIRST on the same point: `prefix_length` and `max_expansions` were checked only while building, so `lenient` hid their refusal where `MatchQueryBuilder` refuses them while parsing. Fixed by AC-4. Also taken: tests of a keyword field with `lenient`, a string boolean, the geo failure without it, and this node's refusal standing; the spec names the `_source` difference. Left: a typed marker for this node's refusals in place of the message suffix, which every refusal shares today through `unsupported`.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test it`, and `scripts/gate.sh --no-coverage`. Not run locally: coverage and mutation, which are left to CI.
