# Verified: `constant_keyword` field type

- AC-1: `a_constant_keyword_needs_a_string_value_and_nothing_else` in crates/doc/tests/it/constant_keyword.rs
- AC-2: `a_document_carries_the_value_or_is_refused` in crates/doc/tests/it/constant_keyword.rs
- AC-3: `the_value_cannot_be_changed_by_a_merge` in crates/doc/tests/it/constant_keyword.rs
- AC-4: `a_constant_keyword_matches_every_document_by_its_value` in crates/node/tests/server/boot_constant_keyword.rs
- AC-5: `a_constant_keyword_inside_a_nested_object_is_refused` in crates/doc/tests/it/constant_keyword.rs
