# Verified: highlight query

Run on 2026-12-09 in a Linux sandbox. The tests were written after the code and passed on their first run, so none was seen red (before the change each key was refused 400). No stock node was run: the semantics are read from `HighlightBuilder.java` and `HighlightPhase.java` of the OpenSearch source, so the expected strings are derived, not recorded.

- AC-1: `a_highlight_query_replaces_the_search_query_for_its_field` in crates/node/tests/server/boot_highlight_query.rs
- AC-2: `a_bad_highlight_query_fails_the_search` in crates/node/tests/server/boot_highlight_query.rs
- AC-3: `the_styled_tags_schema_marks_with_the_first_styled_tag` in crates/node/tests/server/boot_highlight_query.rs, `a_tags_schema_sets_the_tags_where_it_is_read` and `force_source_is_read_and_changes_nothing` in crates/reader/src/fetch/highlight_parse_tests.rs
