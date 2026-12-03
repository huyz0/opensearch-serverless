# Verified: boolean field, queries and fetch

- AC-1: `a_boolean_field_is_searched_by_value_set_and_range` (`crates/node/tests/server/boot_boolean_search.rs`)
- AC-2: `a_boolean_field_is_fetched_as_true_or_false` (`crates/node/tests/server/boot_boolean_search.rs`)
- AC-3: `a_value_is_true_or_false_as_a_boolean_or_its_text`, `terms_match_one_value_both_or_none` and `a_range_matches_as_false_sorts_before_true` (`crates/reader/src/boolean_query_tests.rs`)

Seen red: with the mapping's `boolean` type still read as unsupported, both node tests failed on the refusal.
