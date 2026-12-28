# Verified: `binary` field type

- AC-1: `a_binary_field_is_accepted_and_renders_as_binary` in crates/doc/tests/it/binary_field.rs
- AC-2: `a_base64_value_adds_no_field_and_nothing_else_is_dropped` in crates/doc/tests/it/binary_field.rs
- AC-3: `a_value_that_is_not_base64_is_refused` in crates/doc/tests/it/binary_field.rs
- AC-4: `doc_values_and_store_are_refused_as_unsupported` in crates/doc/tests/it/binary_field.rs
- AC-5: `a_binary_value_is_kept_in_source_and_the_field_is_not_searchable` in crates/node/tests/server/boot_binary_field.rs
