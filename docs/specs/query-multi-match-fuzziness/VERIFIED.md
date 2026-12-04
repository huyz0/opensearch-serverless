# Verified: `fuzziness` on a `multi_match` query

Recorded on 2026-12-04.

- AC-1: `a_fuzzy_multi_match_builds_each_field_as_a_fuzzy_match` (`crates/reader/src/dsl/queries/full_text_fuzzy_tests.rs`)
- AC-2: `a_fuzzy_multi_match_builds_each_field_as_a_fuzzy_match` and `a_fuzzy_multi_match_refuses_what_opensearch_refuses` (`full_text_fuzzy_tests.rs`)
- AC-3: `a_misspelt_term_matches_over_several_fields_with_fuzziness` (`crates/node/tests/it/search_match_fuzziness.rs`)

Each was seen red:
- Both unit tests failed against the refusal of `prefix_length` and `fuzziness` before the change.
- The end-to-end test failed with each field's fuzzy match planted back to a plain match.

`crates/node/tests/it/search_match_fuzziness.rs` was not a module of the `it` binary, so its tests, cited by [query-match-fuzziness](../query-match-fuzziness/VERIFIED.md), never ran. It is one now, and they pass.

Two independent reviews: both MERGE. Their minor points are taken: a negative `prefix_length` is refused after the type's own checks, as the builder does, a non-lenient numeric field's refusal is tested, and the test plan names the test file.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test it`, and `scripts/gate.sh --no-coverage`. Not run locally: coverage and mutation, which are left to CI.
